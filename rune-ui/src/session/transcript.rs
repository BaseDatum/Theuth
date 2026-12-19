//! Virtualized session transcript (`Transcript.tsx`):
//! - `El::virtual_rows` with `virtual_rows_version`, `virtual_rows_append_only()`,
//!   `virtual_rows_prefix_version`, and `ScrollSpec::stick_bottom()`.
//! - Uses `Cx::retype::<State>()` so every row builder passes `&mut Cx<State>` to peer cards.
//! - Handles all 8 `Row` variants (`Entry`, `Run`, `Activity`, `Prompt`, `Batch`, `Group`,
//!   `Form`, `Gap`), fork divider (`Forked from s0 · seq N`), `.paper-enter` entrance transition
//!   (`0.38 s` ease-out, skipped headless), load-earlier pagination via `Tx::read_anchors` +
//!   `store::load_earlier`, upward user scroll immediately releasing `stick_bottom`, centered
//!   column cap (`max_w(768.0)` normal / `max_w(1229.0)` wide), tail widgets (`PendingNote`,
//!   `NextSteps`, live activity spinner line), right-edge `Ruler`, and floating circular
//!   Jump-to-Latest button (`bottom-3`, centered) when unstuck.
//!
//! Lane: `session-transcript-messages`.
//! React source: `crates/desktop/ui/src/components/chat/Transcript.tsx`.

#![allow(dead_code, unused_variables)]

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::{
    Curve, Cursor, Cx, Easing, El, GrowthSpec, LoopSpec, ScrollPos, ScrollSource, ScrollSpec,
    Shadow, Transition, Tx, col, el, row, text,
};

use crate::app::State;
use crate::icons;
use crate::session::{
    CardCtx, Row, SessionActivity, SessionSlice, activity_group_card, approval_group_card,
    batch_approval_card, chrome, element_form_card, message, ruler, scroll, store, tool_run_card,
};
use crate::theme::{radius, text_px, text_sm, text_xs, tok, weight};

const ESTIMATED_ROW_HEIGHT: f32 = 240.0;
const NEAR_TOP_THRESHOLD_PX: f32 = 200.0;
const NORMAL_MAX_W: f32 = 768.0;
const WIDE_MAX_W: f32 = 1229.0;

fn row_key(r: &Row) -> &str {
    match r {
        Row::Entry { key, .. }
        | Row::Run { key, .. }
        | Row::Activity { key, .. }
        | Row::Prompt { key, .. }
        | Row::Batch { key, .. }
        | Row::Group { key, .. }
        | Row::Form { key, .. }
        | Row::Gap { key, .. } => key.as_str(),
    }
}

/// First row index whose entry `seq > fork_seq`, where the `Forked from …` divider belongs.
fn fork_divider_row_index(slice: &SessionSlice) -> Option<usize> {
    let fork_seq = slice.fork_seq?;
    for (idx, r) in slice.rows.iter().enumerate() {
        let seq = match r {
            Row::Entry { entry_idx, .. } => slice.entries.get(*entry_idx).and_then(|e| e.seq),
            Row::Run { entry_indices, .. } => entry_indices
                .first()
                .and_then(|&i| slice.entries.get(i))
                .and_then(|e| e.seq),
            _ => None,
        };
        if let Some(sq) = seq
            && sq > fork_seq
        {
            return Some(idx);
        }
    }
    None
}

/// Renders the virtualized scrollable transcript, tail items, right-edge `Ruler`, and floating
/// Jump-to-Latest button.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>) -> El {
    let t = tok(cx);
    let session_id = ctx.session_id;
    let scroll_key = format!("session/{session_id}/transcript/scroll");
    let list_key = format!("session/{session_id}/transcript/list");

    let Some(slice) = s.session.slices.get(session_id) else {
        return col()
            .key(format!("session/{session_id}/transcript/loading"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .center()
            .gap(8.0)
            .child(if rune::is_headless() {
                icons::loader_2(18.0, t.fg_tertiary)
            } else {
                icons::loader_2(18.0, t.fg_tertiary)
                    .looping(LoopSpec::rotation(1.0).essential(true))
            })
            .child(
                text("Loading session…")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    };

    let row_count = slice.rows.len();
    let effective_prefix = scroll::effective_prefix_version(
        session_id,
        &slice.rows,
        slice.rows_version,
        slice.prefix_version,
    );
    let held_len = s
        .status
        .trays
        .get(session_id)
        .map_or(0, |tr| tr.held.len());
    let mut expanded_hash = 0u64;
    for k in &slice.expanded_keys {
        let mut kh = DefaultHasher::new();
        k.hash(&mut kh);
        expanded_hash ^= kh.finish();
    }
    let ui_ver = {
        let mut uh = DefaultHasher::new();
        s.ui.hash_excluding(&["sidebar/", "status/"], &mut uh);
        uh.finish()
    };
    let width_bucket = if rune::is_headless() {
        ctx.pane_width.min(810.0).round() as i32
    } else {
        (ctx.pane_width.min(810.0) / 64.0).round() as i32
    };
    let cells_sig = (
        s.session.cells.sig(),
        crate::web::revision(),
        crate::term::revision(),
        crate::three_d::ui_revision(),
        crate::session::model3d_card::revision(),
        crate::session::mcp_app_card::revision(),
        crate::typst_doc::preview::raster_revision(),
    );
    let approvals_here = s
        .session
        .approvals
        .values()
        .filter(|a| a.session_id == session_id)
        .count();
    let asks_here = s
        .session
        .asks
        .values()
        .filter(|a| a.session_id == session_id)
        .count();
    let secrets_here = s
        .session
        .secrets
        .values()
        .filter(|a| a.session_id == session_id)
        .count();
    let forms_here = s
        .session
        .forms
        .values()
        .filter(|a| a.session_id == session_id)
        .count();
    let access_notes_here = !s.session.editors.access_notes.is_empty()
        && s.session.editors.access_notes.keys().any(|aid| {
            s.session
                .approvals
                .get(aid)
                .is_some_and(|a| a.session_id == session_id)
        });
    let interactive_bypass = s.session.editors.user_edit.contains_key(session_id)
        || access_notes_here
        || approvals_here > 0
        || asks_here > 0
        || secrets_here > 0
        || forms_here > 0
        || s.session.media_lightboxes.contains_key(session_id)
        || s.session.cells.confirm_line.is_some();

    let v_version = (
        (
            slice.rows_version,
            effective_prefix,
            slice.expanded_keys.len(),
            expanded_hash,
            slice.search_open,
            slice.search_query.as_str(),
            slice.search_match_idx,
            slice.scroll.flash_key.as_deref(),
            ctx.wide,
        ),
        (
            ctx.compact,
            ctx.read_only,
            width_bucket,
            approvals_here,
            asks_here,
            secrets_here,
            forms_here,
            slice.running,
            cx.system_dark(),
        ),
        (
            held_len,
            slice.activity,
            slice.status_text.as_deref(),
            slice.next_steps.len(),
            ui_ver,
            s.session.copy_resets.len(),
            s.panes.web_views.len(),
            cells_sig,
        ),
    );

    let show_ruler = !ctx.compact && ctx.pane_width >= 540.0;
    let stage_version = if interactive_bypass {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TRANSCRIPT_BYPASS_NONCE: AtomicU64 = AtomicU64::new(1);
        TRANSCRIPT_BYPASS_NONCE.fetch_add(1, Ordering::Relaxed)
    } else {
        let mut sh = DefaultHasher::new();
        0x72A0_5C1Du64.hash(&mut sh);
        v_version.hash(&mut sh);
        ctx.pane_leaf.hash(&mut sh);
        row_count.hash(&mut sh);
        slice.entries.len().hash(&mut sh);
        slice.loaded.hash(&mut sh);
        slice.has_more.hash(&mut sh);
        slice.loading_older.hash(&mut sh);
        slice.fork_seq.hash(&mut sh);
        slice.scroll.pinned_bottom.hash(&mut sh);
        slice.scroll.active_row.hash(&mut sh);
        slice.scroll.entering_keys.len().hash(&mut sh);
        show_ruler.hash(&mut sh);
        ctx.compact.hash(&mut sh);
        ctx.wide.hash(&mut sh);
        (ctx.pane_width.round() as i32).hash(&mut sh);
        cx.system_reduced_motion().hash(&mut sh);
        rune::is_headless().hash(&mut sh);
        if let Some(tray) = s.status.trays.get(session_id) {
            for held in &tray.held {
                held.preview.hash(&mut sh);
            }
        }
        for step in &slice.next_steps {
            step.hash(&mut sh);
        }
        sh.finish() | (1u64 << 63)
    };

    let stage_key = format!("session/{session_id}/transcript-stage");
    rune::memo(stage_key, stage_version, || {
        let base_max_w = if ctx.wide { WIDE_MAX_W } else { NORMAL_MAX_W };
        let col_max_w = if ctx.compact {
            base_max_w.min(ctx.pane_width.max(200.0))
        } else {
            base_max_w
        };
        let pad_x = if ctx.compact { 8.0 } else { 16.0 };
        let fork_at = fork_divider_row_index(slice);
        let fork_seq = slice.fork_seq;
        let parent_label = if fork_at.is_some() {
            s.sidebar
                .store
                .index
                .get(session_id, &s.sidebar.store.sessions)
                .or_else(|| {
                    s.sidebar
                        .store
                        .sessions
                        .iter()
                        .find(|sess| sess.id == session_id)
                })
                .and_then(|sess| sess.parent.clone())
                .unwrap_or_else(|| "s0".to_string())
        } else {
            String::new()
        };

        // Capture a lightweight retyped `Cx` handle so the `virtual_rows` builder closure can pass
        // `&mut Cx<State>` to every peer card renderer.
        let base_cx = cx.retype::<State>();
        let sid_key = session_id.to_string();
        let sid_build = session_id.to_string();
        let pane_leaf_owned = ctx.pane_leaf.to_string();
        let read_only = ctx.read_only;
        let compact = ctx.compact;
        let wide = ctx.wide;
        let pane_width = ctx.pane_width;
        let parent_for_rows = parent_label.clone();
        let total_rows = row_count + 1;

        let mut virtual_list_base = col()
            .key(list_key.clone())
            .w_full()
            .min_w(0.0)
            .max_w(col_max_w)
            .px(pad_x)
            .gap(6.0)
            .growth(GrowthSpec::default());
        if !ctx.compact {
            virtual_list_base = virtual_list_base.self_center();
        }
        let virtual_list = virtual_list_base
        .virtual_rows::<State>(
            total_rows,
            ESTIMATED_ROW_HEIGHT,
            move |st: &State, i: usize| {
                if i == row_count {
                    return Cow::Borrowed("transcript/tail");
                }
                st.session
                    .slices
                    .get(&sid_key)
                    .and_then(|sl| sl.rows.get(i))
                    .map(|r| Cow::Borrowed(row_key(r)))
                    .unwrap_or_else(|| Cow::Owned(format!("missing-row-{i}")))
            },
            move |st: &State, i: usize| {
                let mut row_cx = base_cx.retype::<State>();
                let Some(sl) = st.session.slices.get(&sid_build) else {
                    return el().key(format!("session/{sid_build}/row-missing/{i}"));
                };
                if i == row_count {
                    let mut tail = col()
                        .key(format!("session/{sid_build}/transcript-tail"))
                        .w_full()
                        .min_w(0.0)
                        .pb(24.0)
                        .gap(6.0);
                    if let Some(tray) = st.status.trays.get(&sid_build) {
                        for (idx, held) in tray.held.iter().enumerate() {
                            tail = tail.child(chrome::view_pending_note(
                                &mut row_cx,
                                &sid_build,
                                idx,
                                &held.preview,
                            ));
                        }
                    }
                    if sl.running || sl.activity != SessionActivity::Idle {
                        tail = tail.child(chrome::view_activity_line(
                            &mut row_cx,
                            &sid_build,
                            sl.activity,
                            sl.status_text.as_deref(),
                        ));
                    } else if !sl.next_steps.is_empty() {
                        tail = tail.child(chrome::view_next_steps(
                            &mut row_cx,
                            &sid_build,
                            &sl.next_steps,
                            read_only,
                        ));
                    }
                    return tail;
                }
                let Some(row_item) = sl.rows.get(i) else {
                    return el().key(format!("session/{sid_build}/row-oob/{i}"));
                };

                let row_ctx = CardCtx {
                    session_id: &sid_build,
                    pane_leaf: &pane_leaf_owned,
                    read_only,
                    compact,
                    wide,
                    pane_width,
                };

                let rendered = render_row(st, &mut row_cx, &row_ctx, sl, row_item);
                let rkey = row_key(row_item);
                let is_flashing = sl.scroll.flash_key.as_deref() == Some(rkey);
                let is_entering = sl.scroll.entering_keys.contains(rkey);

                let t_row = tok(&row_cx);
                let mut row_box = el()
                    .key(rkey.to_string())
                    .w_full()
                    .min_w(0.0);

                if is_flashing {
                    row_box = row_box
                        .padding(4.0)
                        .radius(radius::MD)
                        .fill(t_row.fg_accent.alpha(0.12))
                        .border(1.0, t_row.fg_accent.alpha(0.45));
                }

                if is_entering && !rune::is_headless() {
                    row_box = row_box
                        .transition(Transition::opacity().combined(Transition::offset(0.0, 6.0)))
                        .transition_motion(
                            Curve::tween(0.38, Easing::EASE_OUT),
                            Curve::tween(0.0, Easing::LINEAR),
                        );
                }

                row_box = row_box.child(rendered);

                if fork_at == Some(i)
                    && let Some(fseq) = fork_seq
                {
                    return col()
                        .key(format!("session/{sid_build}/fork-row/{i}"))
                        .w_full()
                        .min_w(0.0)
                        .child(chrome::view_fork_divider(
                            &mut row_cx,
                            &sid_build,
                            &parent_for_rows,
                            fseq,
                        ))
                        .child(row_box);
                }

                row_box
            },
        )
        .virtual_rows_append_only()
        .virtual_rows_version(v_version)
        .virtual_rows_prefix_version(effective_prefix)
        .virtual_overscan(0.15, 0.15);

    // Top load-earlier banner/indicator
    let top_header = if slice.loading_older {
        row()
            .key(format!("session/{session_id}/loading-older"))
            .w_full()
            .max_w(col_max_w)
            .self_center()
            .justify_center()
            .items_center()
            .gap(6.0)
            .py(10.0)
            .child(if rune::is_headless() {
                icons::loader_2(13.0, t.fg_tertiary)
            } else {
                icons::loader_2(13.0, t.fg_tertiary)
                    .looping(LoopSpec::rotation(1.0).essential(true))
            })
            .child(
                text("Loading earlier messages…")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    } else if slice.has_more {
        let sid_load = session_id.to_string();
        let lkey_load = list_key.clone();
        row()
            .key(format!("session/{session_id}/load-earlier-wrap"))
            .w_full()
            .max_w(col_max_w)
            .self_center()
            .justify_center()
            .py(8.0)
            .child(
                row()
                    .key(format!("session/{session_id}/load-earlier-btn"))
                    .role("button")
                    .label("Load earlier messages")
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(4.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_1)
                    .hover_fill(t.bg_layer_2)
                    .border(1.0, t.border_subtle)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .child(
                        text("Load earlier messages")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        trigger_load_earlier(st, &sid_load, &lkey_load, tx);
                    }),
            )
    } else {
        el().key(format!("session/{session_id}/top-pad")).h(12.0)
    };

    // Empty session state
    let empty_state = if row_count == 0 && slice.loaded && !slice.running {
        Some(
            col()
                .key(format!("session/{session_id}/transcript-empty"))
                .w_full()
                .max_w(col_max_w)
                .self_center()
                .py(48.0)
                .center()
                .gap(6.0)
                .child(icons::message_square(22.0, t.fg_tertiary.alpha(0.5)))
                .child(
                    text("No messages yet")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        )
    } else {
        None
    };

    let sid_bot = session_id.to_string();
    let sid_off = session_id.to_string();
    let skey_off = scroll_key.clone();
    let lkey_off = list_key.clone();

    let mut scroller = col()
        .key(scroll_key.clone())
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .scroll(ScrollSpec::stick_bottom())
        .on_at_bottom_if::<State>(move |st: &mut State, at_bottom: bool| {
            let Some(sl) = st.session.slices.get_mut(&sid_bot) else {
                return false;
            };
            if sl.scroll.pinned_bottom == at_bottom {
                return false;
            }
            sl.scroll.pinned_bottom = at_bottom;
            if at_bottom {
                scroll::note_pinned_bottom(&sid_bot);
            }
            true
        })
        .on_scroll_offset_state::<State>(move |st: &mut State, pos: ScrollPos, tx: &mut Tx| {
            let mut needs_commit = false;
            let near_bottom = pos.max[1] <= 0.0 || (pos.max[1] - pos.offset[1]) <= 24.0;

            // Upward user scroll immediately releases stick-bottom so we never yank the user down.
            if pos.source == ScrollSource::Direct && !near_bottom {
                tx.release_stick_bottom(&skey_off);
                if let Some(sl) = st.session.slices.get_mut(&sid_off)
                    && sl.scroll.pinned_bottom
                {
                    sl.scroll.pinned_bottom = false;
                    needs_commit = true;
                }
            }

            // Update the live scroll fraction + ruler thumb with zero view commits;
            // `active_row` syncs once scroll settles via `SESSION_SCROLL_SETTLE`.
            let frac = if pos.max[1] > 0.0 {
                (pos.offset[1] / pos.max[1]).clamp(0.0, 1.0)
            } else {
                1.0
            };
            scroll::note_scroll_progress(&sid_off, frac, tx);

            // Near top (< 200 px): capture scroll anchors and load earlier page if available.
            let should_load = pos.offset[1] < NEAR_TOP_THRESHOLD_PX
                && st
                    .session
                    .slices
                    .get(&sid_off)
                    .is_some_and(|sl| sl.has_more && !sl.loading_older && sl.loaded);

            if should_load {
                trigger_load_earlier(st, &sid_off, &lkey_off, tx);
                needs_commit = true;
            }

            if !needs_commit {
                tx.live_only();
            }
        })
        .child(top_header);

    if let Some(empty) = empty_state {
        // Standalone tail when the empty state replaces `virtual_list`.
        let mut tail = col()
            .key(format!("session/{session_id}/transcript-tail"))
            .w_full()
            .min_w(0.0)
            .max_w(col_max_w)
            .self_center()
            .px(pad_x)
            .pt(0.0)
            .pb(24.0)
            .gap(6.0);
        if let Some(tray) = s.status.trays.get(session_id) {
            for (idx, held) in tray.held.iter().enumerate() {
                tail = tail.child(chrome::view_pending_note(cx, session_id, idx, &held.preview));
            }
        }
        if slice.running || slice.activity != SessionActivity::Idle {
            tail = tail.child(chrome::view_activity_line(
                cx,
                session_id,
                slice.activity,
                slice.status_text.as_deref(),
            ));
        } else if !slice.next_steps.is_empty() {
            tail = tail.child(chrome::view_next_steps(
                cx,
                session_id,
                &slice.next_steps,
                ctx.read_only,
            ));
        }
        scroller = scroller.child(empty).child(tail);
    } else {
        scroller = scroller.child(virtual_list);
    }

    // Root transcript stage with overlaid right-edge `Ruler` and floating Jump-to-Latest button.
    // Note: `rune::memo(stage_key, ...)` assigns the `session/{id}/transcript-stage` key.
    let mut stage = col()
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .child(scroller);

    // Right-edge turn ruler (hidden in compact / narrow panes)
    if show_ruler {
        stage = stage.child(
            el()
                .key(format!("session/{session_id}/ruler-host"))
                .pin(None, Some(48.0), Some(16.0), Some(48.0))
                .center()
                .child(ruler::view(s, cx, session_id)),
        );
    }

    // Floating circular Jump-to-Latest button (`bottom-3`, centered) when unstuck
    let show_jump = !slice.scroll.pinned_bottom && row_count > 0;
    if show_jump {
        let sid_jump = session_id.to_string();
        let skey_jump = scroll_key.clone();
        stage = stage.child(
            row()
                .key(format!("session/{session_id}/jump-latest-host"))
                .pin(Some(0.0), None, Some(0.0), Some(12.0))
                .justify_center()
                .child(
                    el()
                        .key(format!("session/{session_id}/jump-latest-btn"))
                        .role("button")
                        .label("Jump to latest")
                        .size(36.0, 36.0)
                        .center()
                        .radius(radius::FULL)
                        .fill(t.bg_elevated)
                        .hover_fill(t.bg_layer_2)
                        .border(1.0, t.border_default)
                        .box_shadow(Shadow {
                            x: 0.0,
                            y: 4.0,
                            blur: 10.0,
                            spread: -2.0,
                            color: rune::Color::BLACK.alpha(0.18),
                            inset: false,
                        })
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .help("Jump to latest")
                        .child(icons::arrow_down(16.0, t.fg_primary))
                        .on_press(move |st: &mut State, tx: &mut Tx| {
                            if let Some(sl) = st.session.slices.get_mut(&sid_jump) {
                                sl.scroll.pinned_bottom = true;
                            }
                            scroll::note_pinned_bottom(&sid_jump);
                            tx.scroll_to_bottom(&skey_jump);
                        }),
                ),
        );
    }

    stage
    })
}

fn trigger_load_earlier(s: &mut State, session_id: &str, list_key: &str, tx: &mut Tx) {
    let sid = session_id.to_string();
    tx.read_anchors::<State>(list_key, 4, move |st, anchors, _tx| {
        if let Some(sl) = st.session.slices.get_mut(&sid) {
            sl.scroll.saved_anchor = anchors.into_iter().next();
        }
        store::load_earlier(st, &sid);
    });
}

/// Dispatches all 8 [`Row`] variants to their peer card/message views.
fn render_row(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    slice: &SessionSlice,
    row_item: &Row,
) -> El {
    match row_item {
        Row::Entry {
            entry_idx, prompts, ..
        } => match slice.entries.get(*entry_idx) {
            Some(entry) => message::view_entry(s, cx, ctx, entry, prompts),
            None => el().key(format!(
                "session/{}/missing-entry/{entry_idx}",
                ctx.session_id
            )),
        },
        Row::Run {
            key,
            entry_indices,
            prompts,
        } => tool_run_card::view(s, cx, ctx, key, entry_indices, prompts),
        Row::Activity {
            key,
            items,
            prompts,
        } => activity_group_card::view(s, cx, ctx, key, items, prompts),
        Row::Prompt { prompt, from, .. } => {
            message::view_prompt(s, cx, ctx, prompt, from.as_deref())
        }
        Row::Batch { batch_id, .. } => batch_approval_card::view(s, cx, ctx, batch_id),
        Row::Group { group_id, .. } => approval_group_card::view(s, cx, ctx, group_id),
        Row::Form { form_id, from, .. } => {
            element_form_card::view(s, cx, ctx, form_id, from.as_deref())
        }
        Row::Gap { key, label } => {
            let t = tok(cx);
            row()
                .key(format!("session/{}/gap/{key}", ctx.session_id))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(10.0)
                .py(8.0)
                .child(el().h(1.0).grow(1.0).fill(t.border_subtle))
                .child(
                    text(label.clone())
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(el().h(1.0).grow(1.0).fill(t.border_subtle))
        }
    }
}
