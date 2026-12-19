//! 52 px session header: traffic-light clearance, `SidebarToggle`, editable title (double-click
//! or menu rename), project mineral badge, mode chip, `MemoryBadge`, `StreamHeaderPills`,
//! `Watching` / `EngineChip` / `LoadoutChip` / `PresenceChip`, search button, `PopoutButton`,
//! compact `HeaderMenu`, `SessionMenu` (`⋯`) trigger, Close pane button, and right-side sheet
//! hosts (`Memory`, `Loadout`, `ContextView`, `System prompt`, `Tools`, `Messaging`, `Jobs`,
//! `ShareChat`, and `RestartDialog`).
//!
//! Lane: `session-header`.
//! React source: `crates/desktop/ui/src/components/chat/Header.tsx`.
//!
//! **Decoupling invariant**: never imports `trellis`.
//! **Window drag invariant**: ONLY the empty flex-1 spacer receives `.window_drag()`, so buttons,
//! chips, and the double-clickable title always receive pointer presses cleanly.

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, TextStyle, Tx, col, el, row, text, text_input,
};

use crate::app::{Route, State};
use crate::icons;
use crate::new_chat::header::{MOBILE_BREAKPOINT, corner_pad_left, header_toggle};
use crate::new_chat::pickers::{
    bg_color_for, color_for, harness_glyph, is_harness_session, project_icon,
};
use crate::new_chat::search_trigger::search_trigger;
use crate::new_chat::sidebar_toggle::sidebar_toggle;
use crate::panes::{PopoutTarget, lib_panes, popout_button};
use crate::session::{
    OpenSheet, context_view, header_menu, loadout, memory_panel, peers, share_chat, sheets,
};
use crate::theme::{self, Tok, tok, weight};
use crate::ui::sheet::{
    SheetProps, SheetSide, sheet_description, sheet_header, sheet_title, sheet_with,
};
use crate::ui::{control_ring_color, radius_md, shadow_xs, tooltip};
use crate::wire::types::{ObservedMeta, SessionSummary};

/// Exact header height matching `h-[52px]` in `Header.tsx`.
pub const HEADER_HEIGHT: f32 = 52.0;

/// Threshold width below which a session pane header switches to compact tier (`tier > 0`).
pub const COMPACT_THRESHOLD: f32 = 540.0;

/// Format the session header title matching `headerTitle` in `Header.tsx`.
pub fn header_title(slice_title: Option<&str>, row: Option<&SessionSummary>) -> String {
    if let Some(t) = slice_title
        && !t.trim().is_empty()
    {
        return t.trim().to_owned();
    }
    if let Some(r) = row
        && !r.title.trim().is_empty()
    {
        return r.title.trim().to_owned();
    }
    "Untitled chat".to_owned()
}

/// Source tag label for an observed (watch-only) child session (`sourceTag` in `lib/session-tree.ts`).
fn observed_source_tag(obs: &ObservedMeta) -> String {
    let raw = format!("{:?}", obs);
    if raw.len() > 24 {
        "observed".to_owned()
    } else {
        raw
    }
}

/// Compact inline rename text input mounted inside the header title slot on double-click.
fn view_inline_title_edit(
    s: &State,
    t: &Tok,
    dark: bool,
    session_id: &str,
    pane_leaf: &str,
) -> El {
    let bg = if dark {
        t.input.alpha(0.3)
    } else {
        Color::TRANSPARENT
    };
    let ring = control_ring_color(t, dark, false);
    let sid_submit = session_id.to_owned();
    let sid_esc = session_id.to_owned();
    let sid_blur = session_id.to_owned();

    text_input(&s.sidebar.item.edit_title, theme::text_sm(weight::MEDIUM))
        .key(header_menu::header_inline_rename_key(session_id, pane_leaf))
        .label("Rename chat")
        .single_line()
        .align_y(Align::Center)
        .autofocus()
        .h(28.0)
        .min_w(120.0)
        .max_w(320.0)
        .shrink()
        .px(8.0)
        .py(2.0)
        .radius(radius_md(t))
        .fill(bg)
        .border(1.0, t.input)
        .box_shadow(shadow_xs())
        .color(t.foreground)
        .caret(t.foreground, t.primary.alpha(0.25))
        .focus_border(t.ring)
        .focus_ring(3.0, 0.0, ring)
        .focus_ring_always()
        .on_edit(|s: &mut State| &mut s.sidebar.item.edit_title)
        .on_submit(move |s: &mut State, _tx: &mut Tx| {
            header_menu::commit_header_rename(s, &sid_submit);
        })
        .on_input_key(move |s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if ev.key == Key::Escape {
                header_menu::cancel_header_rename(s, &sid_esc);
                true
            } else {
                false
            }
        })
        .on_focus_change(move |s: &mut State, focused: bool, _tx: &mut Tx| {
            if !focused {
                header_menu::commit_header_rename(s, &sid_blur);
            }
        })
}

/// Project mineral badge (`project_icon` + tinted mineral border/fill).
fn view_project_badge(s: &State, cx: &mut Cx<State>, project: &str, key_prefix: &str) -> El {
    let t = tok(cx);
    let style = s.pickers.project_styles.get(project);
    let color_key = style.and_then(|st| st.color.as_deref());
    let accent = color_for(color_key, t);
    let fill = bg_color_for(color_key, t)
        .map(|c| c.alpha(0.10))
        .unwrap_or(t.bg_layer_2);
    let border = accent.alpha(0.32);

    let pill = row()
        .key(format!("{key_prefix}/project"))
        .h(22.0)
        .items_center()
        .gap(5.0)
        .px(7.0)
        .radius(theme::radius::FULL)
        .fill(fill)
        .border(1.0, border)
        .shrink_by(0.0)
        .max_w(140.0)
        .child(project_icon(s, cx, Some(project), 12.0))
        .child(
            text(project.to_owned())
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(accent)
                .truncate()
                .min_w(0.0),
        );

    tooltip(pill, format!("Project: {project}"))
}

/// Mode chip (e.g., `plan`, `code`, `ask`).
fn view_mode_chip(t: &Tok, mode: &str, key_prefix: &str) -> El {
    let chip = row()
        .key(format!("{key_prefix}/mode"))
        .h(22.0)
        .items_center()
        .px(7.0)
        .radius(theme::radius::FULL)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .shrink_by(0.0)
        .child(
            text(mode.to_owned())
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .truncate(),
        );

    tooltip(chip, format!("Mode: {mode}"))
}

/// Remote owner `EngineChip` (`on <owner>` + online/live/offline dot).
fn view_engine_chip(
    t: &Tok,
    owner_name: &str,
    epoch: u32,
    offline: bool,
    key_prefix: &str,
) -> El {
    let dot_color = if offline {
        t.status_warning_fg
    } else {
        t.status_success_fg
    };
    let status = if offline { "offline" } else { "live" };

    let chip = row()
        .key(format!("{key_prefix}/engine"))
        .h(22.0)
        .items_center()
        .gap(5.0)
        .px(7.0)
        .radius(theme::radius::FULL)
        .fill(if offline {
            t.status_warning_bg
        } else {
            t.bg_layer_2
        })
        .border(
            1.0,
            if offline {
                t.status_warning_border
            } else {
                t.border_subtle
            },
        )
        .shrink_by(0.0)
        .max_w(148.0)
        .child(
            el().size(6.0, 6.0)
                .radius(3.0)
                .fill(dot_color)
                .shrink_by(0.0)
                .a11y_hidden(),
        )
        .child(
            text(format!("on {owner_name}"))
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(if offline {
                    t.status_warning_fg
                } else {
                    t.fg_secondary
                })
                .truncate()
                .min_w(0.0),
        );

    tooltip(chip, format!("Runs on {owner_name} \u{00b7} {status} \u{00b7} epoch {epoch}"))
}

/// Watch-only / read-only `Watching` badge + optional parent crumb (`Parent` in `Header.tsx`).
fn view_watching_badge(
    s: &State,
    t: &Tok,
    parent_id: Option<&str>,
    observed: Option<&ObservedMeta>,
    compact: bool,
    key_prefix: &str,
) -> El {
    let parent_name = parent_id.and_then(|pid| {
        s.sidebar
            .store
            .index
            .get(pid, &s.sidebar.store.sessions)
            .or_else(|| s.sidebar.store.sessions.iter().find(|r| r.id == pid))
            .map(|r| {
                if r.title.trim().is_empty() {
                    "Untitled chat".to_owned()
                } else {
                    r.title.clone()
                }
            })
    });

    let badge = row()
        .key(format!("{key_prefix}/watching-pill"))
        .h(22.0)
        .items_center()
        .gap(4.0)
        .px(7.0)
        .radius(theme::radius::FULL)
        .border(1.0, t.fg_accent.alpha(0.45))
        .shrink_by(0.0)
        .child(icons::eye(12.0, t.fg_accent))
        .child(
            text("Watching")
                .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_accent),
        );

    if compact {
        return badge;
    }

    let mut group = row()
        .key(format!("{key_prefix}/watching"))
        .items_center()
        .gap(6.0)
        .shrink_by(0.0)
        .child(badge);

    if let (Some(pid), Some(pname)) = (parent_id, parent_name) {
        let label = match observed {
            Some(obs) => format!("inside {pname} \u{00b7} {}", observed_source_tag(obs)),
            None => format!("inside {pname}"),
        };
        let pid_owned = pid.to_owned();
        group = group.child(
            el().key(format!("{key_prefix}/watching-parent"))
                .role("link")
                .label(format!("Open parent {pname}"))
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .max_w(160.0)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.route = Route::Session(pid_owned.clone());
                    crate::panes::open_chat(s, pid_owned.clone(), tx);
                })
                .child(
                    text(label)
                        .font(theme::text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .truncate(),
                ),
        );
    }

    group
}

/// Mount active right-side `Sheet` portals & dialogs owned by the header so closing a menu never
/// unmounts the panel it opened.
fn view_header_sheets(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let active_sheet = s
        .session
        .open_sheet
        .as_ref()
        .filter(|(sid, _)| sid == session_id)
        .map(|(_, kind)| *kind);
    let prompt_open = header_menu::is_prompt_sheet_open(s, session_id);

    let mut host = row()
        .key(format!("session/header-sheets/{session_id}"))
        .size(0.0, 0.0);

    // 1. Memory sheet
    {
        let open = active_sheet == Some(OpenSheet::Memory);
        let body = if open {
            memory_panel::view(s, cx, session_id)
        } else {
            el()
        };
        let key = format!("session/sheet/memory/{session_id}");
        host = host.child(sheet_with(
            cx,
            key,
            open,
            body,
            SheetProps::default()
                .side(SheetSide::Right)
                .width(520.0)
                .a11y_label("Session memory")
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    if matches!(s.session.open_sheet, Some((_, OpenSheet::Memory))) {
                        s.session.open_sheet = None;
                    }
                }),
        ));
    }

    // 2. Loadout sheet
    {
        let open = active_sheet == Some(OpenSheet::Loadout);
        let body = if open {
            loadout::view(s, cx, session_id)
        } else {
            el()
        };
        let key = format!("session/sheet/loadout/{session_id}");
        host = host.child(sheet_with(
            cx,
            key,
            open,
            body,
            SheetProps::default()
                .side(SheetSide::Right)
                .width(440.0)
                .a11y_label("Loadout")
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    if matches!(s.session.open_sheet, Some((_, OpenSheet::Loadout))) {
                        s.session.open_sheet = None;
                    }
                }),
        ));
    }

    // 3. Context view sheet
    {
        let open = active_sheet == Some(OpenSheet::ContextView);
        let key = format!("session/sheet/context/{session_id}");
        let title_key = format!("{key}/title");
        let desc_key = format!("{key}/desc");
        let body = if open {
            col()
                .w_full()
                .h_full()
                .min_h(0.0)
                .min_w(0.0)
                .gap(12.0)
                .child(sheet_header(vec![
                    sheet_title(cx, Some(&title_key), "Context"),
                    sheet_description(
                        cx,
                        Some(&desc_key),
                        "What the model sees on the next turn, grouped by role and token budget.",
                    ),
                ]))
                .child(
                    col()
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .min_w(0.0)
                        .child(context_view::view_context(s, cx, session_id)),
                )
        } else {
            el()
        };
        host = host.child(sheet_with(
            cx,
            key,
            open,
            body,
            SheetProps::default()
                .side(SheetSide::Right)
                .width(740.0)
                .title_key(title_key)
                .description_key(desc_key)
                .a11y_label("Context view")
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    if matches!(s.session.open_sheet, Some((_, OpenSheet::ContextView))) {
                        s.session.open_sheet = None;
                    }
                }),
        ));
    }

    // 4. System prompt sheet
    {
        let key = header_menu::prompt_sheet_key(session_id);
        let title_key = format!("{key}/title");
        let desc_key = format!("{key}/desc");
        let sid_close = session_id.to_owned();
        let body = if prompt_open {
            col()
                .w_full()
                .h_full()
                .min_h(0.0)
                .min_w(0.0)
                .gap(12.0)
                .child(sheet_header(vec![
                    sheet_title(cx, Some(&title_key), "System prompt"),
                    sheet_description(
                        cx,
                        Some(&desc_key),
                        "The assembled system instructions sent at the start of the turn.",
                    ),
                ]))
                .child(
                    col()
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .min_w(0.0)
                        .child(context_view::view_prompt(s, cx, session_id)),
                )
        } else {
            el()
        };
        host = host.child(sheet_with(
            cx,
            key,
            prompt_open,
            body,
            SheetProps::default()
                .side(SheetSide::Right)
                .width(680.0)
                .title_key(title_key)
                .description_key(desc_key)
                .a11y_label("System prompt")
                .on_close(move |s: &mut State, _tx: &mut Tx| {
                    header_menu::close_prompt_sheet(s, &sid_close);
                }),
        ));
    }

    // 5. Tools sheet
    {
        let open = active_sheet == Some(OpenSheet::Tools);
        let body = if open {
            sheets::view_tools_sheet(s, cx, session_id)
        } else {
            el()
        };
        let key = format!("session/sheet/tools/{session_id}");
        host = host.child(sheet_with(
            cx,
            key,
            open,
            body,
            SheetProps::default()
                .side(SheetSide::Right)
                .width(520.0)
                .a11y_label("Tools")
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    if matches!(s.session.open_sheet, Some((_, OpenSheet::Tools))) {
                        s.session.open_sheet = None;
                    }
                }),
        ));
    }

    // 6. Messaging sheet
    {
        let open = active_sheet == Some(OpenSheet::Messaging);
        let body = if open {
            sheets::view_messaging_sheet(s, cx, session_id)
        } else {
            el()
        };
        let key = format!("session/sheet/messaging/{session_id}");
        host = host.child(sheet_with(
            cx,
            key,
            open,
            body,
            SheetProps::default()
                .side(SheetSide::Right)
                .width(480.0)
                .a11y_label("Agent messaging")
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    if matches!(s.session.open_sheet, Some((_, OpenSheet::Messaging))) {
                        s.session.open_sheet = None;
                    }
                }),
        ));
    }

    // 7. Jobs sheet
    {
        let open = active_sheet == Some(OpenSheet::Jobs);
        let body = if open {
            sheets::view_jobs_sheet(s, cx, session_id)
        } else {
            el()
        };
        let key = format!("session/sheet/jobs/{session_id}");
        host = host.child(sheet_with(
            cx,
            key,
            open,
            body,
            SheetProps::default()
                .side(SheetSide::Right)
                .width(560.0)
                .a11y_label("Background jobs")
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    if matches!(s.session.open_sheet, Some((_, OpenSheet::Jobs))) {
                        s.session.open_sheet = None;
                    }
                }),
        ));
    }

    // 8. ShareChat dialog (from sibling lane `session-peers-share`)
    if active_sheet == Some(OpenSheet::ShareChat) {
        host = host.child(share_chat::view_dialog(s, cx, session_id));
    }

    // 9. Loadout restart confirmation dialog
    host = host.child(loadout::view_restart_dialog(s, cx, session_id));

    host
}

// ---------------------------------------------------------------------------
// Frozen seam: `header::view`
// ---------------------------------------------------------------------------

/// 52 px session header (`Header.tsx`).
///
/// Frozen signature matching `rune-ui/CONTRACT.md`.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    pane_leaf: &str,
    first: bool,
    read_only: bool,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let win_w = cx.window_width();
    let multi_pane = s.panes.leaves.len() > 1;
    let approx_pane_w = if multi_pane {
        win_w / (s.panes.leaves.len().max(1) as f32)
    } else {
        win_w
    };
    let is_mobile = win_w < MOBILE_BREAKPOINT;
    let popped = s.new_chat.is_popout;
    let nav = first
        && header_toggle(s.new_chat.sidebar_open, is_mobile, s.new_chat.sidebar_rail)
        && !popped;
    let compact = approx_pane_w < COMPACT_THRESHOLD;

    let pad_left = if first {
        corner_pad_left(
            s.new_chat.sidebar_open,
            is_mobile,
            s.new_chat.sidebar_rail,
            popped,
            compact,
        )
    } else if compact {
        8.0
    } else {
        12.0
    };
    let pad_right: f32 = if compact { 8.0 } else { 12.0 };
    let gap: f32 = if compact { 4.0 } else { 8.0 };

    let key_prefix = format!("session/header/{pane_leaf}/{session_id}");
    let header_key = format!("{key_prefix}/bar");

    let slice = s.session.slices.get(session_id);
    let row_summary = s
        .sidebar
        .store
        .index
        .get(session_id, &s.sidebar.store.sessions)
        .or_else(|| {
            s.sidebar
                .store
                .sessions
                .iter()
                .find(|x| x.id == session_id)
        });

    let title = header_title(slice.map(|sl| sl.title.as_str()), row_summary);
    let project = slice
        .and_then(|sl| sl.project.as_deref())
        .filter(|p| !p.trim().is_empty())
        .or_else(|| {
            row_summary
                .and_then(|r| r.project.as_deref())
                .filter(|p| !p.trim().is_empty())
        });
    let mode = slice
        .and_then(|sl| sl.mode.as_deref())
        .filter(|m| !m.trim().is_empty());
    let agent = row_summary.and_then(|r| r.agent.as_deref());
    let harness_session = is_harness_session(agent);
    let observed = row_summary.and_then(|r| r.observed.as_ref());
    let is_watching = read_only || observed.is_some();
    let parent_id = row_summary.and_then(|r| r.parent.as_deref());
    let here = row_summary.map(|r| r.here).unwrap_or(true);
    let remote_owner = (!here).then(|| {
        let owner_id = row_summary.map(|r| r.owner.as_str()).unwrap_or("");
        let name = header_menu::engine_label(owner_id, s.pickers.mesh.as_ref());
        let epoch = row_summary.map(|r| r.epoch).unwrap_or(1);
        let peer_offline = s
            .pickers
            .mesh
            .as_ref()
            .and_then(|m| m.peers.iter().find(|p| p.id == owner_id))
            .is_some_and(|p| !p.reachable);
        let offline = peer_offline || slice.is_some_and(|sl| sl.owner_offline.is_some());
        (name, epoch, offline)
    });

    let shared_guests = slice.map(|sl| sl.shared_guests).unwrap_or(0);
    let search_open = slice.is_some_and(|sl| sl.search_open);

    // Count pending approvals scoped to this session (fallback to global new_chat count when 0)
    let session_pending = s
        .session
        .approvals
        .values()
        .filter(|a| a.session_id == session_id)
        .count();
    let pending_count = if session_pending > 0 {
        session_pending
    } else if s.session.approvals.is_empty() {
        s.new_chat.pending_approvals_count
    } else {
        0
    };

    let inline_editing = !read_only && header_menu::is_header_inline_renaming(session_id, pane_leaf);

    // Memoize the 52 px session header across unrelated commits (scrolling, other-pane activity,
    // background RPC traffic). Bypass whenever inline-renaming, any sheet/menu/dialog is open, or
    // in headless snapshots.
    let should_host_sheets = first
        || s.panes
            .focused
            .as_deref()
            .is_none_or(|focused| focused == pane_leaf);
    let has_open_sheet = s
        .session
        .open_sheet
        .as_ref()
        .is_some_and(|(sid, _)| sid == session_id);
    let any_transient = rune::is_headless()
        || inline_editing
        || has_open_sheet
        || s.sidebar.menu.open_target.is_some()
        || s.ui.is_open(&loadout::restart_dialog_key(session_id))
        || s.ui
            .is_open(&header_menu::compact_menu_key(session_id, pane_leaf))
        || s.ui.is_open(&format!("presence-popover:{session_id}"));

    let memo_ver: u64 = if any_transient {
        use std::sync::atomic::{AtomicU64, Ordering};
        static HEADER_BYPASS_NONCE: AtomicU64 = AtomicU64::new(1);
        HEADER_BYPASS_NONCE.fetch_add(1, Ordering::Relaxed)
    } else {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        0x5E55_4EADu64.hash(&mut h);
        dark.hash(&mut h);
        compact.hash(&mut h);
        nav.hash(&mut h);
        pad_left.to_bits().hash(&mut h);
        pad_right.to_bits().hash(&mut h);
        gap.to_bits().hash(&mut h);
        multi_pane.hash(&mut h);
        first.hash(&mut h);
        read_only.hash(&mut h);
        popped.hash(&mut h);
        should_host_sheets.hash(&mut h);
        s.new_chat.can_popout.hash(&mut h);
        s.new_chat.search_supported.hash(&mut h);
        s.new_chat.sidebar_open.hash(&mut h);
        s.new_chat.sidebar_rail.hash(&mut h);
        s.ui.version().hash(&mut h);
        title.hash(&mut h);
        project.hash(&mut h);
        if let Some(proj) = project {
            if let Some(st) = s.pickers.project_styles.get(proj) {
                st.color.hash(&mut h);
                st.icon.hash(&mut h);
            }
        }
        mode.hash(&mut h);
        agent.hash(&mut h);
        is_watching.hash(&mut h);
        parent_id.hash(&mut h);
        remote_owner.hash(&mut h);
        shared_guests.hash(&mut h);
        search_open.hash(&mut h);
        pending_count.hash(&mut h);
        memory_panel::badge_sig(s, session_id).hash(&mut h);
        loadout::chip_sig(session_id).hash(&mut h);
        peers::presence_sig(s, session_id).hash(&mut h);
        if let Some(st) = s.status.streams.get(session_id) {
            st.streams.len().hash(&mut h);
            st.open_stream_id.hash(&mut h);
            for stream in &st.streams {
                stream.stream_id.hash(&mut h);
                stream.status.hash(&mut h);
                stream.unread.hash(&mut h);
                stream.label.hash(&mut h);
            }
        }
        h.finish() | (1u64 << 63)
    };

    rune::memo(header_key.clone(), memo_ver, || {
    let mut bar = row()
        .role("banner")
        .w_full()
        .min_w(0.0)
        .h(HEADER_HEIGHT)
        .shrink_by(0.0)
        .items_center()
        .pl(pad_left)
        .pr(pad_right)
        .gap(gap);

    // 1. Sidebar search & toggle when `first && nav`
    if nav && !compact && s.new_chat.search_supported {
        bar = bar.child(search_trigger(s, cx));
    }
    if nav {
        bar = bar.child(sidebar_toggle(s, cx));
    }

    // 2. Title slot (editable on double-click when `!read_only`; Eye mark or HarnessGlyph prefix)
    if inline_editing {
        bar = bar.child(view_inline_title_edit(s, t, dark, session_id, pane_leaf));
    } else {
        let mut title_row = row()
            .key(format!("{key_prefix}/title"))
            .items_center()
            .gap(6.0)
            .min_w(0.0)
            .max_w(if compact { 200.0 } else { 320.0 })
            .shrink()
            .radius(radius_md(t))
            .px(4.0)
            .py(4.0);

        if !read_only {
            let sid_dbl = session_id.to_owned();
            let leaf_dbl = pane_leaf.to_owned();
            let title_dbl = title.clone();
            title_row = title_row
                .cursor(Cursor::Text)
                .hover_fill(hover_bg)
                .help("Double-click to rename")
                .on_double_press(move |s: &mut State, tx: &mut Tx| {
                    header_menu::start_header_inline_rename(s, &sid_dbl, &leaf_dbl, &title_dbl, tx);
                });
        }

        if is_watching {
            title_row = title_row.child(icons::eye(14.0, t.fg_accent));
        } else if is_harness_session(agent) {
            title_row = title_row.child(harness_glyph(agent, 14.0, t.fg_secondary));
        }

        title_row = title_row.child(
            text(title.clone())
                .font(theme::text_sm(weight::MEDIUM))
                .color(t.foreground)
                .truncate()
                .min_w(0.0),
        );

        bar = bar.child(title_row);
    }

    // 3. Project mineral badge & mode chip (full tier)
    if !compact {
        if let Some(proj) = project {
            bar = bar.child(view_project_badge(s, cx, proj, &key_prefix));
        }
        if let Some(m) = mode {
            bar = bar.child(view_mode_chip(t, m, &key_prefix));
        }
    }

    // 4. Empty flex-1 spacer — the ONLY element in the session header with `.window_drag()`.
    bar = bar.child(
        row()
            .key(format!("{key_prefix}/drag-spacer"))
            .grow(1.0)
            .min_w(8.0)
            .h_full()
            .window_drag(),
    );

    // 5. Right-side status badges & pills (full tier)
    if !compact {
        if !harness_session
            && let Some(mem_badge) = memory_panel::view_memory_badge(s, cx, session_id)
        {
            bar = bar.child(mem_badge);
        }

        bar = bar.child(crate::status::view_stream_header_pills(s, cx, session_id));

        if is_watching {
            bar = bar.child(view_watching_badge(
                s,
                t,
                parent_id,
                observed,
                false,
                &key_prefix,
            ));
        }

        if let Some((ref owner_name, epoch, offline)) = remote_owner {
            bar = bar.child(view_engine_chip(t, owner_name, epoch, offline, &key_prefix));
        }

        if let Some(loadout_chip) = loadout::view_loadout_chip(s, cx, session_id) {
            bar = bar.child(loadout_chip);
        }

        bar = bar.child(peers::view_presence_chip(s, cx, session_id));

        if shared_guests > 0 {
            let label = if shared_guests == 1 {
                "Shared \u{00b7} 1".to_owned()
            } else {
                format!("Shared \u{00b7} {shared_guests}")
            };
            let sid_sh = session_id.to_owned();
            let shared_pill = row()
                .key(format!("{key_prefix}/shared"))
                .role("button")
                .label(label.clone())
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .h(22.0)
                .items_center()
                .gap(4.0)
                .px(7.0)
                .radius(theme::radius::FULL)
                .border(1.0, t.border)
                .hover_fill(hover_bg)
                .shrink_by(0.0)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.session.open_sheet = Some((sid_sh.clone(), OpenSheet::ShareChat));
                    share_chat::refresh_shares(s, sid_sh.clone());
                })
                .child(icons::contact(12.0, t.fg_secondary))
                .child(
                    text(label)
                        .font(theme::text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary)
                        .truncate(),
                );
            bar = bar.child(shared_pill);
        }

        if pending_count > 0 {
            let sid_pend = session_id.to_owned();
            bar = bar.child(
                row()
                    .key(format!("{key_prefix}/pending"))
                    .role("button")
                    .label("Pending approvals")
                    .help("Pending approvals")
                    .focusable(true)
                    .focus_on_press()
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .h(28.0)
                    .px(8.0)
                    .gap(4.0)
                    .center()
                    .radius(theme::radius::FULL)
                    .fill(Color::TRANSPARENT)
                    .hover_fill(hover_bg)
                    .press_fill(t.accent)
                    .shrink_by(0.0)
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.session.open_sheet = Some((sid_pend.clone(), OpenSheet::Approvals));
                    })
                    .child(
                        el().size(6.0, 6.0)
                            .radius(3.0)
                            .fill(t.status_warning_fg)
                            .a11y_hidden(),
                    )
                    .child(
                        text(pending_count.to_string())
                            .font(TextStyle::new(13.0, 500.0).lh(18.0).features("'tnum' 1"))
                            .color(t.status_warning_fg),
                    ),
            );
        }
    }

    // 6. In-session search toggle button (full tier)
    if !compact {
        let sid_search = session_id.to_owned();
        let search_btn = el()
            .key(format!("{key_prefix}/search-btn"))
            .role("button")
            .label("Search in chat")
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .hover_group()
            .cursor(Cursor::Pointer)
            .size(32.0, 32.0)
            .shrink_by(0.0)
            .center()
            .radius(t.radius)
            .fill(if search_open {
                t.accent
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let sl = s.session.slices.entry(sid_search.clone()).or_default();
                if sl.id.is_empty() {
                    sl.id = sid_search.clone();
                }
                sl.search_open = !sl.search_open;
            })
            .child(
                icons::search(
                    16.0,
                    if search_open {
                        t.foreground
                    } else {
                        t.fg_secondary
                    },
                )
                .group_color(t.foreground),
            );
        bar = bar.child(tooltip(search_btn, "Search in chat (\u{2318}F)"));
    }

    // 7. PopoutButton (hidden when already popped)
    if s.new_chat.can_popout && !popped {
        let close_leaf = (multi_pane && !pane_leaf.is_empty()).then(|| pane_leaf.to_owned());
        bar = bar.child(popout_button::view_with_close(
            s,
            cx,
            format!("{key_prefix}/popout"),
            PopoutTarget::Session(session_id.to_owned()),
            close_leaf,
        ));
    }

    // 8. Compact chevron `HeaderMenu` (when narrow)
    if compact {
        let pop_key = header_menu::compact_menu_key(session_id, pane_leaf);
        let mut rows_vec: Vec<El> = Vec::new();

        if nav && s.new_chat.search_supported {
            rows_vec.push(header_menu::menu_row(
                cx,
                format!("{pop_key}/row-global-search"),
                Some(icons::search(16.0, t.fg_secondary)),
                "Search chats",
                None,
                None,
                &pop_key,
                Some(Box::new(|s: &mut State, _tx: &mut Tx| {
                    s.new_chat.status_notice =
                        Some("Global search is not ported in this surface yet.".to_owned());
                })),
            ));
        }

        {
            let sid = session_id.to_owned();
            rows_vec.push(header_menu::menu_row(
                cx,
                format!("{pop_key}/row-search"),
                Some(icons::search(16.0, t.fg_secondary)),
                "Search in chat",
                None,
                None,
                &pop_key,
                Some(Box::new(move |s: &mut State, _tx: &mut Tx| {
                    let sl = s.session.slices.entry(sid.clone()).or_default();
                    if sl.id.is_empty() {
                        sl.id = sid.clone();
                    }
                    sl.search_open = !sl.search_open;
                })),
            ));
        }

        if let Some(proj) = project {
            let icon = project_icon(s, cx, Some(proj), 16.0);
            rows_vec.push(header_menu::menu_row(
                cx,
                format!("{pop_key}/row-project"),
                Some(icon),
                "Project",
                Some(proj.to_owned()),
                None,
                &pop_key,
                None,
            ));
        }

        if is_watching {
            rows_vec.push(header_menu::menu_row(
                cx,
                format!("{pop_key}/row-watching"),
                Some(icons::eye(16.0, t.fg_accent)),
                "Watching",
                parent_id.map(|p| p.to_owned()),
                Some(t.fg_accent),
                &pop_key,
                None,
            ));
        }

        if let Some((ref owner_name, epoch, offline)) = remote_owner {
            rows_vec.push(header_menu::menu_row(
                cx,
                format!("{pop_key}/row-owner"),
                Some(icons::network(16.0, t.fg_secondary)),
                "Runs on",
                Some(format!(
                    "{owner_name} \u{00b7} {}epoch {epoch}",
                    if offline { "offline \u{00b7} " } else { "" }
                )),
                None,
                &pop_key,
                None,
            ));
        }

        if !harness_session {
            let sid = session_id.to_owned();
            rows_vec.push(header_menu::menu_row(
                cx,
                format!("{pop_key}/row-memory"),
                Some(icons::brain(16.0, t.fg_secondary)),
                "Memory",
                None,
                None,
                &pop_key,
                Some(Box::new(move |s: &mut State, _tx: &mut Tx| {
                    s.session.open_sheet = Some((sid.clone(), OpenSheet::Memory));
                    memory_panel::fetch_memory(s, &sid, false);
                })),
            ));
        }

        {
            let sid = session_id.to_owned();
            rows_vec.push(header_menu::menu_row(
                cx,
                format!("{pop_key}/row-loadout"),
                Some(icons::sliders_horizontal(16.0, t.fg_secondary)),
                "Loadout",
                None,
                None,
                &pop_key,
                Some(Box::new(move |s: &mut State, _tx: &mut Tx| {
                    s.session.open_sheet = Some((sid.clone(), OpenSheet::Loadout));
                    loadout::fetch_loadout(s, &sid, false);
                    loadout::fetch_profiles(s, false);
                })),
            ));
        }

        if shared_guests > 0 {
            let sid = session_id.to_owned();
            rows_vec.push(header_menu::menu_row(
                cx,
                format!("{pop_key}/row-shared"),
                Some(icons::contact(16.0, t.fg_secondary)),
                "Shared",
                Some(format!("{shared_guests} active")),
                None,
                &pop_key,
                Some(Box::new(move |s: &mut State, _tx: &mut Tx| {
                    s.session.open_sheet = Some((sid.clone(), OpenSheet::ShareChat));
                    share_chat::refresh_shares(s, sid.clone());
                })),
            ));
        }

        if pending_count > 0 {
            let sid = session_id.to_owned();
            rows_vec.push(header_menu::menu_row(
                cx,
                format!("{pop_key}/row-pending"),
                None,
                "Pending approvals",
                Some(pending_count.to_string()),
                Some(t.status_warning_fg),
                &pop_key,
                Some(Box::new(move |s: &mut State, _tx: &mut Tx| {
                    s.session.open_sheet = Some((sid.clone(), OpenSheet::Tools));
                    sheets::fetch_tools(s, &sid, false);
                })),
            ));
        }

        bar = bar.child(header_menu::view_compact_header_menu(
            s,
            cx,
            session_id,
            pane_leaf,
            &header_key,
            pending_count > 0,
            rows_vec,
        ));
    }

    // 9. `⋯` SessionMenu trigger + dropdown
    bar = bar.child(header_menu::view(s, cx, session_id));

    // 10. Close pane button when in multi-pane layout (`onClose` in `Header.tsx`)
    if multi_pane && !pane_leaf.is_empty() {
        let leaf_close = pane_leaf.to_owned();
        let close_btn = el()
            .key(format!("{key_prefix}/close-pane"))
            .role("button")
            .label("Close pane")
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .hover_group()
            .cursor(Cursor::Pointer)
            .size(36.0, 36.0)
            .shrink_by(0.0)
            .center()
            .radius(t.radius)
            .fill(Color::TRANSPARENT)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                lib_panes::close_leaves(s, &[leaf_close.clone()], true, false);
            })
            .child(icons::x(20.0, t.fg_secondary).group_color(t.foreground));
        bar = bar.child(tooltip(close_btn, "Close pane"));
    }

    // 11. Mount active sheet/dialog hosts for this session once (on focused pane or `first`).
    if should_host_sheets {
        bar = bar.child(view_header_sheets(s, cx, session_id));
    }

    bar
    })
}
