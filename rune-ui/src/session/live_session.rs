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
    CardCtx, OpenSheet, artifact_panel, banners, chrome, context_view, header, header_menu,
    loadout, memory_panel, search_session, share_chat, sheets, transcript,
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
    let t = tok(cx);
    let root_key = format!("session/{session_id}/live/{pane_leaf}");
    let pane_width = cx
        .layout_size(&root_key)
        .map(|[w, _]| w)
        .filter(|w| *w > 0.0)
        .unwrap_or_else(|| cx.window_width().max(320.0));

    let slice = s.session.slices.get(session_id);
    let wide = slice.is_some_and(|sl| sl.wide) && pane_width >= WIDE_TOGGLE_MIN_WIDTH;
    let compact = pane_width < COMPACT_WIDTH_THRESHOLD;
    let effective_read_only = read_only || slice.is_some_and(|sl| sl.read_only);
    let artifact_call_id = slice.and_then(|sl| sl.artifact_panel_call_id.as_deref());

    let streams_state = s.status.streams.get(session_id);
    let has_streams = streams_state.is_some_and(|st| !st.streams.is_empty());
    let has_open_stream = streams_state.is_some_and(|st| st.open_stream_id.is_some());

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
        if pane_width >= WIDE_TOGGLE_MIN_WIDTH {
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
        .key(root_key)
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
        .child(header::view(s, cx, session_id, pane_leaf, first, effective_read_only))
        .child(banners::view_stack(s, cx, session_id))
        .child(search_session::view(s, cx, session_id))
        .child(stage_row)
        .child(status::view_background_area(s, cx, session_id))
        .child(footer_composer);

    if artifact_call_id.is_some() && compact {
        shell = shell.child(artifact_panel::view_sheet(s, cx, session_id));
    }

    // Mount active sheet / dialog portal when opened for this session
    if let Some((ref open_sid, sheet_kind)) = s.session.open_sheet
        && open_sid == session_id
    {
        let sheet_key = format!("session/{session_id}/sheet/{sheet_kind:?}");
        let overlay = match sheet_kind {
            OpenSheet::HeaderMenu => header_menu::view(s, cx, session_id),
            OpenSheet::ShareChat => share_chat::view_dialog(s, cx, session_id),
            OpenSheet::Broadcast => chrome::view_broadcast_dialog(s, cx, session_id),
            OpenSheet::Memory
            | OpenSheet::Loadout
            | OpenSheet::ContextView
            | OpenSheet::Tools
            | OpenSheet::Approvals
            | OpenSheet::Messaging
            | OpenSheet::Jobs => {
                let (inner, width) = match sheet_kind {
                    OpenSheet::Memory => (memory_panel::view(s, cx, session_id), 440.0),
                    OpenSheet::Loadout => (loadout::view(s, cx, session_id), 460.0),
                    OpenSheet::ContextView => (context_view::view_context(s, cx, session_id), 520.0),
                    OpenSheet::Tools => (sheets::view_tools_sheet(s, cx, session_id), 460.0),
                    OpenSheet::Approvals => (sheets::view_approvals_sheet(s, cx, session_id), 440.0),
                    OpenSheet::Messaging => (sheets::view_messaging_sheet(s, cx, session_id), 440.0),
                    OpenSheet::Jobs => (sheets::view_jobs_sheet(s, cx, session_id), 460.0),
                    _ => unreachable!(),
                };
                crate::ui::sheet_with(
                    cx,
                    sheet_key,
                    true,
                    inner,
                    crate::ui::SheetProps::default()
                        .side(crate::ui::SheetSide::Right)
                        .width(width)
                        .gap(0.0)
                        .on_close(|st: &mut State, _tx: &mut Tx| {
                            st.session.open_sheet = None;
                        }),
                )
            }
        };
        shell = shell.child(overlay);
    }

    shell
}
