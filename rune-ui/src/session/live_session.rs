//! Live session view shell (`LiveSession.tsx` + `routes/c.$session.tsx`).
//!
//! Full vertical layout:
//! 1. `header::view`
//! 2. `banners::view_stack`
//! 3. `search_session::view` (when `slice.search_open`)
//! 4. Horizontal stage row (`.grow(1.0).min_w(0.0).min_h(0.0)`):
//!    - Optional `status::view_stream_rail` (when streams exist)
//!    - `transcript::view` (with measured `pane_width` + `compact` / `wide` flags)
//!    - Optional docked `status::view_stream_drawer` (when a stream is open)
//!    - Optional `artifact_panel::view_panel` (when `slice.artifact_panel_call_id` is `Some`)
//! 5. `status::view_background_area`
//! 6. Composer row: `chrome::view_observed_bar` when read-only/observed, else
//!    `status::view_session_composer` + bottom-left wide-layout toggle pill when `pane_width >= 864`.
//! 7. Active `OpenSheet` portals/dialogs (`HeaderMenu`, `Memory`, `Loadout`, `ContextView`,
//!    `Tools`, `Messaging`, `Jobs`, `ShareChat`, `Broadcast`).
//!
//! Lane: `session-transcript-messages`.
//! React sources:
//! - `crates/desktop/ui/src/routes/c.$session.tsx`
//! - `crates/desktop/ui/src/components/chat/LiveSession.tsx`
//!
//! **Decoupling invariant**: MUST NEVER import `trellis`.

#![allow(dead_code, unused_variables)]

use rune::{Cursor, Cx, El, KeyEvent, Tx, col, el, row};

use crate::app::State;
use crate::icons;
use crate::session::{
    CardCtx, OpenSheet, artifact_panel, banners, chrome, header, header_menu, loadout,
    memory_panel, search_session, share_chat, sheets, transcript,
};
use crate::status;
use crate::theme::{radius, tok};

const COMPACT_WIDTH_THRESHOLD: f32 = 520.0;
const WIDE_TOGGLE_MIN_WIDTH: f32 = 864.0;

/// Renders the complete live session view inside a workspace pane or root stage.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    pane_leaf: &str,
    first: bool,
    read_only: bool,
) -> El {
    let root_key = format!("session/{session_id}/live/{pane_leaf}");
    let pane_width = cx
        .layout_size(&root_key)
        .map(|[w, _]| w)
        .filter(|w| *w > 0.0)
        .unwrap_or_else(|| {
            if first {
                cx.window_width().max(320.0)
            } else {
                (cx.window_width() * 0.4).clamp(320.0, 560.0)
            }
        });

    let slice = s.session.slices.get(session_id);
    let wide = first && slice.is_some_and(|sl| sl.wide) && pane_width >= WIDE_TOGGLE_MIN_WIDTH;
    let compact = pane_width < COMPACT_WIDTH_THRESHOLD;
    let effective_read_only = read_only || slice.is_some_and(|sl| sl.read_only);
    let artifact_call_id = slice.and_then(|sl| sl.artifact_panel_call_id.as_deref());

    let streams_state = s.status.streams.get(session_id);
    let has_streams = streams_state.is_some_and(|st| !st.streams.is_empty());
    let has_open_stream = streams_state.is_some_and(|st| st.open_stream_id.is_some());
    let tray = s.status.trays.get(session_id);

    let has_open_sheet = s
        .session
        .open_sheet
        .as_ref()
        .is_some_and(|(sid, _)| sid == session_id);
    let any_transient = rune::is_headless()
        || has_open_sheet
        || header_menu::is_header_inline_renaming(session_id, pane_leaf)
        || slice.is_some_and(|sl| {
            sl.search_open
                || sl.running
                || !sl.loaded
                || sl.loading_older
                || sl.artifact_panel_call_id.is_some()
        })
        || has_streams
        || has_open_stream
        || tray.is_some_and(|tr| {
            tr.horizon_open
                || tr.horizon_anim > 0.0
                || tr.contact_allow_pending.is_some()
                || !tr.held.is_empty()
        })
        || s.session.approvals.values().any(|a| a.session_id == session_id)
        || s.session.asks.values().any(|a| a.session_id == session_id)
        || s.session.secrets.values().any(|a| a.session_id == session_id)
        || s.session.forms.values().any(|a| a.session_id == session_id)
        || s.session.editors.user_edit.contains_key(session_id)
        || s.session.editors.access_notes.contains_key(session_id)
        || s.session.media_lightboxes.contains_key(session_id)
        || s.composer.add_menu_open
        || s.composer.stop_hold_menu_open
        || s.composer.send_context_menu_open
        || s.composer.send_playing_until.is_some()
        || !matches!(
            s.composer.stop_hold,
            crate::composer::stop_button::HoldPhase::Idle
        )
        || !matches!(
            s.composer.voice.stage,
            crate::composer::voice_hold::VoiceStage::Idle
        )
        || s.composer.voice.dictating
        || s.composer.voice.talk_here
        || !s.composer.editor.text.is_empty()
        || !s.composer.queued.is_empty()
        || s.composer.busy
        || s.composer.status_notice.is_some()
        || s.slash.word.is_some()
        || s.slash.last_feedback.is_some()
        || s.attach.has_held()
        || s.meta.model_menu_open
        || s.meta.combobox_open.is_some()
        || s.meta.context_menu_open
        || s.meta.memory_panel_open
        || s.meta.shield_menu_open
        || s.meta.cost_dialog_open
        || s.meta.context_picker.is_open()
        || s.ui.is_open(&loadout::restart_dialog_key(session_id))
        || s.ui
            .is_open(&header_menu::compact_menu_key(session_id, pane_leaf))
        || s.ui.is_open(&format!("presence-popover:{session_id}"));

    let memo_ver: u64 = if any_transient {
        use std::sync::atomic::{AtomicU64, Ordering};
        static LIVE_SESSION_BYPASS_NONCE: AtomicU64 = AtomicU64::new(1);
        LIVE_SESSION_BYPASS_NONCE.fetch_add(1, Ordering::Relaxed)
    } else {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        0x11FE_5E55u64.hash(&mut h);
        session_id.hash(&mut h);
        pane_leaf.hash(&mut h);
        (pane_width.round() as i32).hash(&mut h);
        compact.hash(&mut h);
        wide.hash(&mut h);
        first.hash(&mut h);
        effective_read_only.hash(&mut h);
        wide.hash(&mut h);
        compact.hash(&mut h);
        (pane_width >= WIDE_TOGGLE_MIN_WIDTH).hash(&mut h);
        (pane_width >= 640.0).hash(&mut h);
        (pane_width >= 540.0).hash(&mut h);
        (pane_width >= 440.0).hash(&mut h);
        ((pane_width.min(810.0) / 64.0).round() as i32).hash(&mut h);
        cx.system_dark().hash(&mut h);
        cx.system_reduced_motion().hash(&mut h);
        cx.system_reduced_transparency().hash(&mut h);
        std::mem::discriminant(&s.conn).hash(&mut h);
        s.ui.hash_excluding(&["sidebar/", "status/"], &mut h);
        s.status.pause_all.hash(&mut h);
        s.panes.leaves.len().hash(&mut h);
        s.panes.focused.as_deref().hash(&mut h);
        s.panes.popouts.len().hash(&mut h);
        s.panes.tiles.len().hash(&mut h);
        s.panes.web_views.len().hash(&mut h);
        s.new_chat.sidebar_open.hash(&mut h);
        s.new_chat.sidebar_rail.hash(&mut h);
        s.new_chat.is_popout.hash(&mut h);
        s.new_chat.can_popout.hash(&mut h);
        s.new_chat.search_supported.hash(&mut h);
        if let Some(sl) = slice {
            sl.rows_version.hash(&mut h);
            sl.prefix_version.hash(&mut h);
            sl.freshness.hash(&mut h);
            sl.title.hash(&mut h);
            sl.project.hash(&mut h);
            sl.model.hash(&mut h);
            sl.mode.hash(&mut h);
            sl.has_more.hash(&mut h);
            sl.status_text.hash(&mut h);
            sl.expanded_keys.len().hash(&mut h);
            sl.todos.len().hash(&mut h);
            sl.next_steps.len().hash(&mut h);
            sl.resume_available.hash(&mut h);
            sl.orphans_count.hash(&mut h);
            sl.owner_offline.hash(&mut h);
            sl.shared_guests.hash(&mut h);
            sl.private_locked.hash(&mut h);
            sl.unreachable.hash(&mut h);
            sl.scroll.pinned_bottom.hash(&mut h);
            sl.scroll.active_row.hash(&mut h);
            sl.scroll.flash_key.hash(&mut h);
        }
        if let Some(row) = s
            .sidebar
            .store
            .index
            .get(session_id, &s.sidebar.store.sessions)
        {
            row.title.hash(&mut h);
            row.project.hash(&mut h);
            row.running.hash(&mut h);
            row.owner.hash(&mut h);
            row.here.hash(&mut h);
            row.agent.hash(&mut h);
            row.observed.is_some().hash(&mut h);
        }
        memory_panel::badge_sig(s, session_id).hash(&mut h);
        loadout::chip_sig(session_id).hash(&mut h);
        crate::session::peers::presence_sig(s, session_id).hash(&mut h);
        s.meta.composer_sig(Some(session_id)).hash(&mut h);
        s.composer.is_running().hash(&mut h);
        s.composer.running_sessions.contains(session_id).hash(&mut h);
        s.composer.descendants.hash(&mut h);
        s.composer.has_exports.hash(&mut h);
        s.composer.can_dictate.hash(&mut h);
        s.composer.remote_runs_on.hash(&mut h);
        s.composer.stream_refusal.hash(&mut h);
        s.composer.outbox.held_of(session_id).len().hash(&mut h);
        if let Some(tr) = tray {
            tr.advisor_enabled.hash(&mut h);
            tr.web_enabled.hash(&mut h);
            tr.web_provider.hash(&mut h);
            tr.double_active.hash(&mut h);
            tr.tool_envs.len().hash(&mut h);
            tr.tray_items.len().hash(&mut h);
            tr.subagents.len().hash(&mut h);
        }
        s.session.cells.sig().hash(&mut h);
        crate::web::revision().hash(&mut h);
        crate::term::revision().hash(&mut h);
        crate::three_d::ui_revision().hash(&mut h);
        crate::session::model3d_card::revision().hash(&mut h);
        crate::session::mcp_app_card::revision().hash(&mut h);
        crate::typst_doc::preview::raster_revision().hash(&mut h);
        h.finish() | (1u64 << 63)
    };

    rune::memo(root_key, memo_ver, || {
        let t = tok(cx);
        let ctx = CardCtx {
            session_id,
            pane_leaf,
            read_only: effective_read_only,
            compact,
            wide,
            pane_width,
        };

        // Horizontal stage row: optional StreamRail + Transcript + optional StreamDrawer + optional ArtifactPanel
        let mut stage_row = row()
            .key(format!("session/{session_id}/stage-row/{pane_leaf}"))
            .w_full()
            .min_w(0.0)
            .min_h(0.0)
            .grow(1.0);

        if has_streams {
            stage_row = stage_row.child(status::view_stream_rail(s, cx, session_id));
        }

        stage_row = stage_row.child(transcript::view(s, cx, &ctx));

        if has_open_stream {
            stage_row = stage_row.child(status::view_stream_drawer(s, cx, session_id));
        }

        if let Some(call_id) = artifact_call_id {
            if !compact {
                stage_row = stage_row.child(artifact_panel::view_panel(s, cx, session_id, call_id));
            }
        }

        // Bottom composer or read-only observed bar
        let footer_composer = if effective_read_only {
            chrome::view_observed_bar(s, cx, session_id)
        } else {
            let mut comp_wrap = el()
                .key(format!("session/{session_id}/composer-wrap/{pane_leaf}"))
                .w_full()
                .min_w(0.0)
                .child(status::view_session_composer(s, cx, session_id, wide));

            // Bottom-left wide-layout toggle pill when pane is wide enough (`>= 864px`)
            if first && pane_width >= WIDE_TOGGLE_MIN_WIDTH {
                let sid_wide = session_id.to_string();
                let toggle_tip = if wide {
                    "Narrow reading column"
                } else {
                    "Widen reading column"
                };
                comp_wrap = comp_wrap.child(
                    el()
                        .key(format!("session/{session_id}/wide-toggle/{pane_leaf}"))
                        .role("button")
                        .label(toggle_tip)
                        .pin(None, None, Some(14.0), Some(14.0))
                        .size(28.0, 28.0)
                        .center()
                        .radius(radius::MD)
                        .fill(t.bg_layer_1.alpha(0.85))
                        .hover_fill(t.bg_layer_2)
                        .border(1.0, t.border_subtle)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .help(toggle_tip)
                        .child(if wide {
                            icons::fold_horizontal(14.0, t.fg_secondary)
                        } else {
                            icons::unfold_horizontal(14.0, t.fg_secondary)
                        })
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            let sl = crate::session::store::slice_mut(st, &sid_wide);
                            sl.wide = !sl.wide;
                        }),
                );
            }

            comp_wrap
        };

        let sid_find = session_id.to_string();
        let search_input_key = format!("session/{session_id}/search-input");

        let mut shell = col()
            .w_full()
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .fill(t.bg_page)
            .on_key_preview(move |st: &mut State, ev: &KeyEvent, tx: &mut Tx| -> bool {
                if ev.is_command('f') {
                    let sl = crate::session::store::slice_mut(st, &sid_find);
                    sl.search_open = !sl.search_open;
                    if sl.search_open {
                        tx.focus(search_input_key.clone(), true);
                    }
                    return true;
                }
                false
            })
            .child(header::view(
                s,
                cx,
                session_id,
                pane_leaf,
                first,
                effective_read_only,
            ))
            .child(banners::view_stack(s, cx, session_id))
            .child(search_session::view(s, cx, session_id))
            .child(stage_row)
            .child(status::view_background_area(s, cx, session_id))
            .child(footer_composer);

        if artifact_call_id.is_some() && compact {
            shell = shell.child(artifact_panel::view_sheet(s, cx, session_id));
        }

        // Mount active sheet / dialog portal when opened for this session
        // (Memory, Loadout, ContextView, Tools, Messaging, Jobs are mounted by header::view).
        if let Some((ref open_sid, sheet_kind)) = s.session.open_sheet
            && open_sid == session_id
        {
            let sheet_key = format!("session/{session_id}/sheet/{sheet_kind:?}");
            let overlay = match sheet_kind {
                OpenSheet::HeaderMenu => Some(header_menu::view(s, cx, session_id)),
                OpenSheet::ShareChat => Some(share_chat::view_dialog(s, cx, session_id)),
                OpenSheet::Broadcast => Some(chrome::view_broadcast_dialog(s, cx, session_id)),
                OpenSheet::Approvals => {
                    let body = sheets::view_approvals_sheet(s, cx, session_id);
                    Some(crate::ui::sheet_with(
                        cx,
                        sheet_key,
                        true,
                        body,
                        crate::ui::SheetProps::default()
                            .side(crate::ui::SheetSide::Right)
                            .width(440.0)
                            .gap(0.0)
                            .on_close(|st: &mut State, _tx: &mut Tx| {
                                st.session.open_sheet = None;
                            }),
                    ))
                }
                OpenSheet::Memory
                | OpenSheet::Loadout
                | OpenSheet::ContextView
                | OpenSheet::Tools
                | OpenSheet::Messaging
                | OpenSheet::Jobs => None,
            };
            if let Some(ov) = overlay {
                shell = shell.child(ov);
            }
        }

        shell
    })
}
