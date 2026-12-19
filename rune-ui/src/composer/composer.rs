//! Main `Composer` component — port of `crates/desktop/ui/src/components/chat/Composer.tsx`.
//!
//! Layout and pixel parity with the Tauri/React app:
//! - Outer centered container: `w-full max-w-[768px] px-4 pb-2` (or `px-2 pb-1` compact)
//! - Above-box strips: outbox waiting status, remote-start status, unsent retry banner,
//!   inline notice banner, `QueuedChips`, and parked-skill / prompt-suffix pill row
//! - Composer box (`key("composer/box")`, wrapped with `attach::attach_drop_handlers`):
//!   - `rounded-2xl` (16 pt) `border border-border-subtle bg-elevated px-3 pb-2 shadow-sm`
//!   - `pt-1` (4 pt) when top `ComposerMeta` renders, `pt-2.5` (10 pt) otherwise
//!   - Row 0: `crate::composer_meta::composer_meta(s, cx)`
//!   - Held attachments strip: `crate::composer::attach::attachments(s, cx)`
//!   - Row 1: full-width auto-growing multi-line `text_input` (`key("composer/editor")`,
//!     `min-h-8` = 32 pt, `max-h-[200px]` / `184px` with meta, `px-1 py-1`, `text-[17px] leading-6`)
//!     + visual dictation bar + voice-hold cancel hint
//!   - Row 2 (`key("composer/bar")`): `mt-1 flex items-center gap-1` (2 pt when `< 300 pt`)
//!     - Left: voice `DeleteNote` / `RecordingMeta`, `+` `AddMenu`, `ContextButton`, `ApprovalShield`
//!     - Middle `flex-1` slot (`key("composer-meta/model-slot")`): right-aligned `ComposerModel`
//!     - Right: `TalkControls`, `MicButton`, tail `SendButton` / `StopHoldMenu` + `StopButton` (or `SendNote`)
//! - Anchored overlays: `slash::slash_menu(s, cx)`, `attach::attach_picker(s, cx)`, `voice_hold::voice_layer(s, cx)`

use std::time::Duration;

use rune::{
    Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, ScrollSpec, TextStyle, Tx, col, el, row, text,
    text_input,
};

use crate::app::State;
use crate::composer::add_menu::add_menu;
use crate::composer::attach;
use crate::composer::composer_icons::{BAR_TIGHT_PX, NARROW_BOX_PX, bar_gap_px};
use crate::composer::composer_state::{ComposerPhase, phase};
use crate::composer::drafts::SuffixScope;
use crate::composer::queued_chips::queued_chips;
use crate::composer::send::{
    ComposerGesture, cancel_session, discard_outbox_for, handle_gesture, refocus_composer,
    send_as_parallel_stream, submit,
};
use crate::composer::send_button::{SendButtonProps, Tail, TailButton, hands_off, send_button};
use crate::composer::slash;
use crate::composer::stop_button::{StopAct, StopVerb, stop_button, stop_hold_menu};
use crate::composer::voice_hold::{
    self, VoiceStage, cancel_hint, delete_note, dictation_bar, mic_button, recording_meta,
    send_note, talk_controls, voice_layer,
};
use crate::composer::ComposerMode;
use crate::composer_meta::{
    ComposerModelProps, approval_shield, composer_meta, composer_model, context_button,
};
use crate::icons;
use crate::theme::tok;
use crate::wire::types::CancelScope;

const EDITOR_MIN_H: f32 = 32.0;
const EDITOR_MAX_H: f32 = 200.0;
const EDITOR_MAX_H_WITH_META: f32 = 184.0;
const ESC_POLL_MS: u64 = 50;

/// Replace whitespace and hyphens with non-breaking equivalents so machine names stay on one line
/// (`unbroken` in `Composer.tsx`).
fn unbroken(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push('\u{00A0}');
                prev_ws = true;
            }
        } else {
            prev_ws = false;
            if ch == '-' {
                out.push('\u{2011}');
            } else {
                out.push(ch);
            }
        }
    }
    out
}

/// Exact port of `placeholderFor` (`Composer.tsx` lines 236–243).
pub fn placeholder_for(
    read_only: bool,
    running: bool,
    exports: bool,
    skill: Option<&str>,
    runs_on: Option<&str>,
    short: bool,
) -> String {
    let remote = runs_on
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|name| {
            let on = unbroken(name);
            if short {
                format!("Runs on {on}")
            } else {
                format!("Message \u{2014} runs on {on}")
            }
        });

    if read_only {
        return "Talking \u{2014} speak, or stop the talk to type".to_string();
    }
    if running {
        if exports {
            return "Send privately\u{2026}".to_string();
        }
        return remote.unwrap_or_else(|| "Send to steer\u{2026}".to_string());
    }
    if let Some(sk) = skill.filter(|s| !s.is_empty()) {
        return format!("Words for {sk} (optional)");
    }
    remote.unwrap_or_else(|| "\u{2026}".to_string())
}

/// Resolve the display label for a remote target engine id (used for placeholder & starting strip).
fn remote_machine_label(s: &State, engine_id: Option<&str>) -> Option<String> {
    let id = engine_id.map(str::trim).filter(|e| !e.is_empty())?;
    if let Some(mesh) = s.pickers.mesh.as_ref().or(s.new_chat.mesh.as_ref()) {
        if mesh.self_id == id {
            return None;
        }
        if let Some(peer) = mesh.peers.iter().find(|p| p.id == id) {
            if !peer.name.is_empty() {
                return Some(peer.name.clone());
            }
        }
    }
    Some(id.chars().take(12).collect())
}

/// Main composer component (`CONTRACT.md`: `crate::composer::composer(s, cx, mode)`).
pub fn composer(s: &State, cx: &mut Cx<State>, mode: ComposerMode) -> El {
    let t = tok(cx);
    let session = mode.session_id().map(str::to_string);
    let draft_key = mode.draft_key().to_string();

    let box_w = cx.layout_size("composer/box").map(|[w, _]| w);
    let bar_w = cx.layout_size("composer/bar").map(|[w, _]| w);
    let bar_tight = bar_w.is_some_and(|w| w > 0.0 && w < BAR_TIGHT_PX);
    let narrow = box_w.is_some_and(|w| w > 0.0 && w < NARROW_BOX_PX);

    let stage = s.composer.voice.stage;
    let voice_idle = stage == VoiceStage::Idle;
    let talk_column = s.composer.voice.talk_here && !s.composer.voice.talk_typing;
    let read_only = s.composer.read_only || talk_column;

    let running = session.is_some() && s.composer.is_running();
    let steers_len = s.composer.live_steers_count();
    let filled = s.composer.is_filled(&s.attach);
    let editor_empty = s.composer.editor.text.trim().is_empty();
    let uploading = s.attach.is_uploading();

    let sel = if session.is_none() {
        Some(s.pickers.selection())
    } else {
        None
    };

    let waiting_reason = sel.as_ref().and_then(|x| x.waiting_reason.clone());
    let target_engine = sel.as_ref().and_then(|x| x.engine.as_deref());
    let runs_on = if session.is_none() {
        remote_machine_label(s, target_engine)
    } else {
        s.composer.remote_runs_on.clone()
    };

    let parked_skills = session
        .as_deref()
        .map(|sid| s.composer.drafts.parked_skills_for(sid))
        .unwrap_or(&[]);
    let parked_skill_str = if parked_skills.is_empty() {
        None
    } else {
        Some(parked_skills.join(", "))
    };
    let active_suffix = s.composer.drafts.suffixes.get(&draft_key);

    let ph = phase(running, steers_len);
    let stopping = matches!(ph, ComposerPhase::Running | ComposerPhase::Queued);
    let blocked = s.composer.busy || uploading || read_only;

    // Determine whether the top ComposerMeta hairline row renders (Session mode with cached meta).
    let has_top_meta = session.as_deref().is_some_and(|sid| {
        s.meta.sessions.get(sid).is_some_and(|m| {
            m.context_used.is_some() || m.cost.is_some() || m.memory.is_some()
        })
    });

    // Compute hand-off animation flag (`handsOff` from `Composer.tsx`).
    let next_tail = Tail {
        session: session.clone(),
        button: Some(if stopping {
            TailButton::Stop
        } else {
            TailButton::Send
        }),
    };
    let reduced = cx.system_reduced_motion();
    let arrive = s
        .composer
        .prev_tail
        .as_ref()
        .is_some_and(|prev| hands_off(prev, &next_tail, reduced));
    let send_playing = s.composer.send_playing_until.is_some();

    let placeholder = placeholder_for(
        read_only,
        running,
        s.composer.has_exports,
        parked_skill_str.as_deref(),
        runs_on.as_deref(),
        narrow,
    );

    let model_slot_w = cx
        .layout_size("composer-meta/model-slot")
        .map(|[w, _]| w.round() as i32);
    let route_sid = match &s.route {
        crate::app::Route::NewChat | crate::app::Route::View(_) => None,
        crate::app::Route::Session(id) => Some(id.as_str()),
    };
    let dark = cx.system_dark();
    let waiting_outbox = s.composer.outbox.held_of(&draft_key);
    let remote_start_machine = session
        .as_deref()
        .and_then(|sid| s.composer.remote_start.machine_for(sid));
    let has_unsent = s
        .composer
        .drafts
        .get_ref(&draft_key)
        .and_then(|d| d.unsent.as_ref())
        .is_some();

    let any_transient = rune::is_headless()
        || s.composer.add_menu_open
        || s.composer.stop_hold_menu_open
        || s.composer.send_context_menu_open
        || s.composer.send_playing_until.is_some()
        || !voice_idle
        || s.composer.voice.dictating
        || s.composer.voice.talk_here
        || !s.composer.queued.is_empty()
        || s.composer.status_notice.is_some()
        || s.composer.queue_error.is_some()
        || s.composer.editor.preedit().is_some()
        || !s.attach.held.is_empty()
        || !s.attach.uploads.is_empty()
        || s.attach.pinned.is_some()
        || s.attach.drag_over
        || s.attach.open_chip_popover.is_some()
        || s.attach.lightbox.is_some()
        || s.attach.text_editor.is_some()
        || s.attach.picker.open
        || s.attach.status_notice.is_some()
        || s.slash.is_open()
        || s.slash.last_feedback.is_some()
        || s.meta.model_menu_open
        || s.meta.context_menu_open
        || s.meta.shield_menu_open
        || s.meta.cost_dialog_open
        || s.meta.memory_panel_open
        || s.meta.combobox_open.is_some()
        || s.meta.context_picker.is_open();

    let memo_ver: u64 = if any_transient {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COMPOSER_BYPASS_NONCE: AtomicU64 = AtomicU64::new(1);
        COMPOSER_BYPASS_NONCE.fetch_add(1, Ordering::Relaxed)
    } else {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        0xC039_05E2u64.hash(&mut h);
        dark.hash(&mut h);
        reduced.hash(&mut h);
        draft_key.hash(&mut h);
        route_sid.hash(&mut h);
        bar_tight.hash(&mut h);
        narrow.hash(&mut h);
        model_slot_w.hash(&mut h);
        s.composer.editor.text.hash(&mut h);
        s.composer.editor.anchor.hash(&mut h);
        s.composer.editor.focus.hash(&mut h);
        s.composer.editor.focused.hash(&mut h);
        s.composer.auto_focus.hash(&mut h);
        s.composer.busy.hash(&mut h);
        read_only.hash(&mut h);
        running.hash(&mut h);
        steers_len.hash(&mut h);
        filled.hash(&mut h);
        uploading.hash(&mut h);
        waiting_reason.hash(&mut h);
        runs_on.hash(&mut h);
        parked_skill_str.hash(&mut h);
        active_suffix
            .map(|sf| (&sf.id, &sf.name, &sf.text))
            .hash(&mut h);
        has_top_meta.hash(&mut h);
        arrive.hash(&mut h);
        s.composer.has_exports.hash(&mut h);
        s.composer.descendants.hash(&mut h);
        s.composer.can_dictate.hash(&mut h);
        s.composer.stream_refusal.hash(&mut h);
        waiting_outbox.len().hash(&mut h);
        remote_start_machine.hash(&mut h);
        has_unsent.hash(&mut h);
        s.meta.composer_sig(session.as_deref()).hash(&mut h);
        if route_sid != session.as_deref() {
            s.meta.composer_sig(route_sid).hash(&mut h);
        }
        s.ui.version().hash(&mut h);
        h.finish() | (1u64 << 63)
    };

    let build_inner = |cx: &mut Cx<State>| -> El {
    // ---- Above-box strips ----
    let mut inner = col()
        .key("composer/container")
        .w_full()
        .max_w(768.0)
        .px(16.0)
        .pb(8.0);

    // 1. Offline outbox waiting strip (`Waiting to reconnect…`)
    if !waiting_outbox.is_empty() {
        inner = inner.child(waiting_strip(
            cx,
            draft_key.clone(),
            waiting_outbox.len(),
            waiting_outbox[0].preview.clone(),
        ));
    }

    // 2. Remote-start status strip (`Starting on <machine>…`)
    if let Some(machine) = remote_start_machine {
        inner = inner.child(remote_starting_strip(cx, machine));
    }

    // 3. Unsent retry banner (70 SEND-NEVER-LOSES)
    if session.is_some() && has_unsent && !s.composer.busy {
        inner = inner.child(unsent_banner(cx, mode.clone()));
    }

    // 4. Inline status/error notice (dismissible)
    if let Some(notice) = s
        .composer
        .status_notice
        .as_deref()
        .or_else(|| s.slash.last_feedback.as_ref().map(|f| f.text.as_str()))
    {
        let is_err = s.composer.status_notice.is_some()
            || s.slash.last_feedback.as_ref().is_some_and(|f| f.is_error);
        inner = inner.child(notice_banner(cx, notice, is_err));
    }

    // 5. Queued steers strip (`QueuedChips`)
    if let Some(sid) = session.as_deref()
        && let Some(chips) = queued_chips(s, cx, sid)
    {
        inner = inner.child(chips);
    }

    // 6. Parked skills + prompt suffix pill row
    if !parked_skills.is_empty() || active_suffix.is_some() {
        inner = inner.child(pill_row(
            cx,
            draft_key.clone(),
            session.clone(),
            parked_skills,
            active_suffix,
        ));
    }

    // ---- Composer Box (`key("composer/box")`) ----
    let max_h = if has_top_meta {
        EDITOR_MAX_H_WITH_META
    } else {
        EDITOR_MAX_H
    };
    let top_pad = if has_top_meta { 4.0 } else { 10.0 };

    // Text editor (`text_input` wrapped in auto-grow scroll viewport)
    let mode_for_change = mode.clone();
    let mode_for_paste = mode.clone();
    let mode_for_keys = mode.clone();

    let mut editor = text_input(&s.composer.editor, TextStyle::new(17.0, 400.0).lh(24.0))
        .key("composer/editor")
        .label("Message")
        .w_full()
        .px(4.0)
        .py(4.0)
        .color(t.fg_primary)
        .placeholder(placeholder, t.fg_tertiary)
        .read_only(read_only)
        .reveal_caret_on_focus(true)
        .animate_edit_layout()
        .on_edit(|s: &mut State| &mut s.composer.editor)
        .on_input_change(move |s: &mut State, _tx: &mut Tx| {
            let dk = mode_for_change.draft_key().to_string();
            let current = s.composer.editor.text.clone();
            let caret = s.composer.editor.focus;
            s.composer.drafts.set_text(&dk, current.clone());
            s.attach.reconcile_text(&current);
            s.attach.on_composer_text_changed(&current, caret);
            s.slash.sync_from_text(&current, caret);
            if s.slash.raw_cmd.is_some() && !current.starts_with('/') {
                s.slash.raw_cmd = None;
            }
        })
        .on_input_paste(move |s: &mut State, content, _tx: &mut Tx| {
            // 1. Pasted OS files go directly into held attachments.
            if !content.files().is_empty() {
                s.attach.add_file_paths(content.files());
                return true;
            }
            // 2. Large text pastes (> 5 lines or > 400 chars) tokenize into a held TextCard
            //    with an inline `⟦paste n⟧` token; short pastes fall through to native insert.
            let raw = content.text();
            if raw.is_empty() {
                return false;
            }
            let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
            let tokenized = s.attach.tokenize_paste(&normalized);
            if tokenized == normalized {
                return false;
            }
            s.composer.editor.insert_user(&tokenized);
            let dk = mode_for_paste.draft_key().to_string();
            let current = s.composer.editor.text.clone();
            let caret = s.composer.editor.focus;
            s.composer.drafts.set_text(&dk, current.clone());
            s.attach.reconcile_text(&current);
            s.attach.on_composer_text_changed(&current, caret);
            s.slash.sync_from_text(&current, caret);
            true
        })
        .on_key_preview(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            handle_editor_key_preview(s, ev, &mode_for_keys, tx)
        })
        .on_key_up(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if matches!(ev.key, Key::Escape) && s.composer.stop_gesture.is_held() {
                let _ = s.composer.stop_gesture.step(StopAct::Up { t: tx.clock() });
                if s.composer.stop_hold_wake_armed {
                    s.composer.stop_hold_wake_armed = false;
                    tx.cancel_wake(crate::bg::wake_keys::COMPOSER_STOP_HOLD);
                }
            }
            false
        });

    if s.composer.auto_focus && !read_only {
        editor = editor.autofocus();
    }

    let editor_scroll = col()
        .key("composer/editor-scroll")
        .w_full()
        .shrink()
        .min_h(EDITOR_MIN_H)
        .max_h(max_h)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(editor);

    // Row 1: text region + optional dictation visual bar + voice-hold cancel hint
    let mut text_region = col().key("composer/text-region").w_full().min_w(0.0);

    if talk_column {
        text_region = text_region.child(talk_column_stub(cx));
    } else {
        text_region = text_region.child(editor_scroll);
        if s.composer.voice.dictating {
            text_region = text_region.child(dictation_bar(cx));
        }
        if matches!(stage, VoiceStage::Held | VoiceStage::Cancelled) {
            text_region = text_region.child(cancel_hint(s, cx));
        }
    }

    // Row 2: toolbar (`key("composer/bar")`)
    let mut bar = row()
        .key("composer/bar")
        .w_full()
        .mt(4.0)
        .items_center()
        .gap(bar_gap_px(bar_tight));

    if stage == VoiceStage::Locked {
        bar = bar.child(delete_note(cx, bar_tight));
    }
    if !voice_idle {
        bar = bar.child(recording_meta(s, cx));
    }

    // `+` Add menu
    if !read_only {
        bar = bar.child(add_menu(s, cx, bar_tight));
    }

    // Context ring & Approval shield sit left of the ModelSlot spacer (Composer.tsx lines 2294-2296)
    if !read_only && voice_idle {
        bar = bar.child(context_button(s, cx));
        bar = bar.child(approval_shield(s, cx));
    }

    // 215 C2: `flex-1` ModelSlot spacer — right-aligned model picker that steps down as room narrows.
    if voice_idle {
        bar = bar.child(composer_model(
            s,
            cx,
            ComposerModelProps {
                session: session.clone(),
                room: None,
            },
        ));
    } else {
        bar = bar.child(
            row()
                .key("composer-meta/model-slot-empty")
                .grow(1.0)
                .min_w(0.0),
        );
    }

    // Talk controls (visual states; backend stubbed)
    if let Some(talk_el) = talk_controls(
        s,
        cx,
        s.composer.can_dictate,
        s.composer.busy,
        editor_empty,
        bar_tight,
    ) {
        bar = bar.child(talk_el);
    }

    // Mic button (visual states; dictation/voice-note backends stubbed)
    if !talk_column && s.composer.can_dictate && !s.composer.voice.dictating {
        bar = bar.child(mic_button(s, cx, s.composer.busy, bar_tight));
    }

    // Tail button(s): Send / Stop / Voice SendNote
    if stage == VoiceStage::Locked {
        bar = bar.child(send_note(cx, s.composer.busy, bar_tight));
    } else if !talk_column && voice_idle {
        if stopping {
            if let Some(sid) = session.clone() {
                if filled || ph == ComposerPhase::Queued {
                    bar = bar.child(send_button(
                        s,
                        cx,
                        SendButtonProps {
                            running: true,
                            filled,
                            has_queued: ph == ComposerPhase::Queued,
                            blocked,
                            waiting: waiting_reason.clone(),
                            show_fork_option: true,
                            stream_refusal: s.composer.stream_refusal.clone(),
                            tight: bar_tight,
                            playing: send_playing,
                            arrive,
                        },
                    ));
                }
                if !s.composer.queued.is_empty() {
                    bar = bar.child(stop_hold_menu(s, cx, sid.clone()));
                }
                bar = bar.child(stop_button(
                    s,
                    cx,
                    sid,
                    s.composer.descendants,
                    bar_tight,
                ));
            }
        } else {
            bar = bar.child(send_button(
                s,
                cx,
                SendButtonProps {
                    running: false,
                    filled,
                    has_queued: false,
                    blocked,
                    waiting: waiting_reason,
                    show_fork_option: false,
                    stream_refusal: None,
                    tight: bar_tight,
                    playing: send_playing,
                    arrive,
                },
            ));
        }
    }

    // Assemble composer box (`key("composer/box")`)
    let border_col = if s.attach.drag_over {
        t.fg_accent.alpha(0.6)
    } else {
        t.border_subtle
    };

    let mut box_el = col()
        .key("composer/box")
        .w_full()
        .radius(16.0)
        .border(1.0, border_col)
        .fill(t.bg_elevated)
        .px(12.0)
        .pb(8.0)
        .pt(top_pad)
        .shadow(1.0, 2.0, t.fg_primary.alpha(0.05));

    // Row 0: top hairline meta bar (`13%  ~$44`)
    if session.is_some() {
        box_el = box_el.child(composer_meta(s, cx));
    }

    // Held attachments strip (chips, pasted text cards, upload tiles, lightbox)
    box_el = box_el.child(attach::attachments(s, cx));

    // Row 1 (editor) + Row 2 (toolbar)
    box_el = box_el.child(text_region).child(bar);

    // Wrap outer box with OS file drop handlers
    let box_el = attach::attach_drop_handlers(box_el);

    inner = inner
        .child(box_el)
        .child(slash::slash_menu(s, cx))
        .child(attach::attach_picker(s, cx));

    if let Some(layer) = voice_layer(s, cx) {
        inner = inner.child(layer);
    }

    inner
    };

    if rune::is_headless() {
        return col()
            .key("composer/root")
            .w_full()
            .items_center()
            .child(build_inner(cx));
    }

    let memo_key = format!("composer/root/{draft_key}");
    rune::memo(memo_key, memo_ver, || {
        col().w_full().items_center().child(build_inner(cx))
    })
}

/// Keyboard preview handler installed on `"composer/editor"` (`El::on_key_preview`).
///
/// Order of precedence (matching `Composer.tsx` `onKeyDown` + `lib/stop-gesture.ts`):
/// 1. `AttachPicker` keyboard navigation when open (`attach_picker_handle_key`)
/// 2. `SlashMenu` keyboard navigation (`Up`/`Down`/`Tab`/`Enter`/`Escape`) when open
/// 3. `Escape`:
///    - Closes open composer popovers (`add_menu`, `stop_hold_menu`, `send_context_menu`)
///    - While a session turn is running: feeds `StopGestureState` (tap/triple-tap/0.7 s hold)
/// 4. `Shift+Enter` or `Option/Alt+Enter`: returns `false` so Rune inserts `\n`
/// 5. `Cmd/Ctrl+Shift+Enter`: forks into a parallel stream (Session mode)
/// 6. `Cmd/Ctrl+Enter`: interject / interrupt (`ComposerGesture::Interrupt`)
/// 7. Plain `Enter`: executes a slash command when typed, otherwise submits (`ComposerGesture::Press`)
fn handle_editor_key_preview(
    s: &mut State,
    ev: &KeyEvent,
    mode: &ComposerMode,
    tx: &mut Tx,
) -> bool {
    if attach::attach_picker::attach_picker_handle_key(s, ev, tx) {
        return true;
    }
    if slash::handle_key(s, ev, tx) {
        return true;
    }

    match &ev.key {
        Key::Escape => {
            if s.composer.add_menu_open {
                s.composer.add_menu_open = false;
                return true;
            }
            if s.composer.stop_hold_menu_open {
                s.composer.stop_hold_menu_open = false;
                return true;
            }
            if s.composer.send_context_menu_open {
                s.composer.send_context_menu_open = false;
                return true;
            }
            if let Some(sid) = mode.session_id()
                && s.composer.is_running()
            {
                let verb = s.composer.stop_gesture.step(StopAct::Down {
                    t: tx.clock(),
                    repeat: tx.key_repeat(),
                });
                if s.composer.stop_gesture.is_held() {
                    s.composer.stop_hold_wake_armed = true;
                    tx.wake_after_key(
                        crate::bg::wake_keys::COMPOSER_STOP_HOLD,
                        Duration::from_millis(ESC_POLL_MS),
                    );
                }
                if let Some(v) = verb {
                    let scope = match v {
                        StopVerb::Root => CancelScope::Root,
                        StopVerb::Tree => CancelScope::Tree,
                    };
                    cancel_session(
                        s,
                        sid.to_string(),
                        scope,
                        crate::wire::types::CancelReason::Stop,
                        false,
                        tx,
                    );
                }
                return true;
            }
            false
        }
        Key::Enter => {
            // Shift+Enter or Alt/Option+Enter inserts a newline inside Rune's text_input.
            if ev.mods.shift && !ev.mods.cmd && !ev.mods.ctrl {
                return false;
            }
            if ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl {
                return false;
            }
            // Cmd/Ctrl+Shift+Enter: send as parallel stream (Session mode).
            if (ev.mods.cmd || ev.mods.ctrl) && ev.mods.shift {
                if mode.session_id().is_some() {
                    send_as_parallel_stream(s, tx);
                    return true;
                }
                return false;
            }
            // Cmd/Ctrl+Enter: interject / interrupt.
            if ev.mods.cmd || ev.mods.ctrl {
                handle_gesture(s, ComposerGesture::Interrupt, tx);
                return true;
            }
            // Plain Enter: slash command if matched (and not armed as raw harness command),
            // otherwise normal press (send / queue / flush).
            let trimmed = s.composer.editor.text.trim().to_string();
            if !trimmed.is_empty()
                && s.slash.raw_cmd.is_none()
                && s.slash.line_is_command(&trimmed)
            {
                let dk = mode.draft_key().to_string();
                s.composer.editor.replace_text("");
                s.composer.drafts.clear(&dk);
                s.slash.reset();
                match slash::run_command(s, &trimmed, tx) {
                    Ok(()) => {
                        if let Some(surface) = s.slash.pending_surface.take() {
                            open_slash_surface(s, surface);
                        }
                    }
                    Err(err) => {
                        s.composer.status_notice = Some(err);
                    }
                }
                refocus_composer(s, tx);
                return true;
            }

            handle_gesture(s, ComposerGesture::Press, tx);
            true
        }
        _ => false,
    }
}

/// Wire slash command surface requests (`/model`, `/effort`, `/context`) into mounted composer popovers.
fn open_slash_surface(s: &mut State, surface: slash::SlashSurface) {
    match surface {
        slash::SlashSurface::Model => {
            s.meta.open_model_menu(false);
        }
        slash::SlashSurface::Context => {
            s.meta.context_menu_open = true;
        }
        slash::SlashSurface::Prompt => {
            s.composer.add_menu_open = true;
            s.composer.add_menu_step = crate::composer::add_menu::AddMenuStep::Prompts;
        }
        slash::SlashSurface::Jobs | slash::SlashSurface::Todos | slash::SlashSurface::Memory => {
            s.composer.status_notice = Some(format!(
                "{surface:?} panel is part of a later port surface."
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// Above-box strips & banners
// ---------------------------------------------------------------------------

/// Offline outbox waiting strip (`Composer.tsx` `waiting.length > 0`).
fn waiting_strip(cx: &Cx<State>, draft_key: String, count: usize, preview: String) -> El {
    let t = tok(cx);
    let label = if count == 1 {
        format!("Waiting to reconnect \u{2014} {preview}")
    } else {
        format!("Waiting to reconnect \u{2014} {count} messages queued")
    };

    row()
        .key("composer/waiting-strip")
        .role("status")
        .w_full()
        .mb(6.0)
        .items_center()
        .gap(8.0)
        .radius(t.radius + 4.0)
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_1)
        .px(12.0)
        .py(6.0)
        .child(
            icons::loader_2(14.0, t.fg_tertiary)
                .key("composer/waiting-spinner")
                .looping(LoopSpec::rotation(1.0).essential(true))
                .a11y_hidden(),
        )
        .child(
            text(label)
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_secondary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            el().key("composer/waiting-discard")
                .role("button")
                .label("Discard queued offline message")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .px(8.0)
                .py(2.0)
                .radius(t.radius - 2.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.bg_layer_2)
                .press_fill(t.bg_layer_3)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    discard_outbox_for(s, &draft_key);
                })
                .child(
                    text("Discard")
                        .font(TextStyle::new(12.0, 500.0).lh(16.0))
                        .color(t.fg_secondary),
                ),
        )
}

/// Remote machine start strip (`183 §5.6`: `"Starting on <machine>…"`).
fn remote_starting_strip(cx: &Cx<State>, machine: &str) -> El {
    let t = tok(cx);
    row()
        .key("composer/remote-starting")
        .role("status")
        .w_full()
        .mb(6.0)
        .items_center()
        .gap(8.0)
        .radius(t.radius + 4.0)
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_1)
        .px(12.0)
        .py(6.0)
        .child(
            icons::loader_2(14.0, t.fg_tertiary)
                .key("composer/remote-starting-spinner")
                .looping(LoopSpec::rotation(1.0).essential(true))
                .a11y_hidden(),
        )
        .child(
            text(format!("Starting on {machine}\u{2026}"))
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_secondary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
}

/// Unsent draft alert banner (`Composer.tsx`: `70 SEND-NEVER-LOSES`).
fn unsent_banner(cx: &Cx<State>, mode: ComposerMode) -> El {
    let t = tok(cx);
    let dk = mode.draft_key().to_string();
    let retry_mode = mode;

    row()
        .key("composer/unsent-banner")
        .role("alert")
        .w_full()
        .mb(6.0)
        .items_center()
        .gap(8.0)
        .radius(t.radius + 4.0)
        .border(1.0, t.status_warning_border.alpha(0.3))
        .fill(t.status_warning_bg.alpha(0.4))
        .px(12.0)
        .py(6.0)
        .child(icons::circle_alert(14.0, t.status_warning_fg).a11y_hidden())
        .child(
            text("Not sent \u{2014} your message is still here.")
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            el().key("composer/unsent-discard")
                .role("button")
                .label("Discard unsent draft")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .px(8.0)
                .py(2.0)
                .radius(t.radius - 2.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.bg_layer_2)
                .press_fill(t.bg_layer_3)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.composer.drafts.clear(&dk);
                    s.attach.clear_held();
                    s.composer.editor.replace_text("");
                    s.composer.status_notice = None;
                })
                .child(
                    text("Discard")
                        .font(TextStyle::new(12.0, 500.0).lh(16.0))
                        .color(t.fg_secondary),
                ),
        )
        .child(
            el().key("composer/unsent-retry")
                .role("button")
                .label("Retry send")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .px(8.0)
                .py(2.0)
                .radius(t.radius - 2.0)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border.alpha(0.45))
                .hover_fill(t.status_warning_border.alpha(0.2))
                .press_fill(t.status_warning_border.alpha(0.3))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    submit(s, retry_mode.clone(), false, tx);
                })
                .child(
                    text("Retry")
                        .font(TextStyle::new(12.0, 500.0).lh(16.0))
                        .color(t.status_warning_fg),
                ),
        )
}

/// Dismissible inline status or error banner above the composer.
fn notice_banner(cx: &Cx<State>, msg: &str, is_error: bool) -> El {
    let t = tok(cx);
    let (bg, border, icon_col) = if is_error {
        (
            t.status_danger_bg.alpha(0.55),
            t.status_danger_fg.alpha(0.3),
            t.status_danger_fg,
        )
    } else {
        (t.bg_layer_1, t.border_subtle, t.fg_secondary)
    };

    row()
        .key("composer/notice-banner")
        .role("status")
        .w_full()
        .mb(6.0)
        .items_center()
        .gap(8.0)
        .radius(t.radius + 4.0)
        .border(1.0, border)
        .fill(bg)
        .px(12.0)
        .py(6.0)
        .child(icons::circle_alert(14.0, icon_col).a11y_hidden())
        .child(
            text(msg.to_string())
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
        .child(
            el().key("composer/notice-dismiss")
                .role("button")
                .label("Dismiss notice")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .size(20.0, 20.0)
                .center()
                .radius(10.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.bg_layer_2)
                .press_fill(t.bg_layer_3)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.composer.status_notice = None;
                    s.slash.last_feedback = None;
                })
                .child(icons::x(12.0, t.fg_tertiary)),
        )
}

/// Parked skills & active prompt suffix pill row (`PillRow` in `Composer.tsx`).
fn pill_row(
    cx: &Cx<State>,
    draft_key: String,
    session: Option<String>,
    parked_skills: &[String],
    suffix: Option<&crate::composer::drafts::Suffix>,
) -> El {
    let t = tok(cx);
    let mut r = row()
        .key("composer/pill-row")
        .w_full()
        .mb(6.0)
        .flex_wrap()
        .items_center()
        .gap(6.0);

    for skill in parked_skills {
        let sk_name = skill.clone();
        let sid_rm = session.clone().unwrap_or_default();
        r = r.child(
            row()
                .key(format!("composer/skill-pill-{skill}"))
                .items_center()
                .gap(4.0)
                .h(24.0)
                .pl(8.0)
                .pr(4.0)
                .radius(12.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(icons::sparkles(12.0, t.fg_accent).a11y_hidden())
                .child(
                    text(format!("/{skill}"))
                        .font(TextStyle::new(12.0, 500.0).lh(16.0))
                        .color(t.fg_primary),
                )
                .child(
                    el().key(format!("composer/skill-pill-rm-{skill}"))
                        .role("button")
                        .label(format!("Remove /{skill}"))
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .size(16.0, 16.0)
                        .center()
                        .radius(8.0)
                        .fill(Color::TRANSPARENT)
                        .hover_fill(t.bg_layer_2)
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            s.composer.drafts.remove_parked_skill(&sid_rm, &sk_name);
                        })
                        .child(icons::x(10.0, t.fg_tertiary)),
                ),
        );
    }

    if let Some(suf) = suffix {
        let dk_rm = draft_key;
        let scope_tag = match suf.scope {
            SuffixScope::Once => "once",
            SuffixScope::Always => "always",
        };
        r = r.child(
            row()
                .key(format!("composer/suffix-pill-{}", suf.id))
                .items_center()
                .gap(4.0)
                .h(24.0)
                .pl(8.0)
                .pr(4.0)
                .radius(12.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(icons::message_square_plus(12.0, t.fg_secondary).a11y_hidden())
                .child(
                    text(format!("{} \u{00B7} {scope_tag}", suf.name))
                        .font(TextStyle::new(12.0, 500.0).lh(16.0))
                        .color(t.fg_primary),
                )
                .child(
                    el().key("composer/suffix-pill-rm")
                        .role("button")
                        .label(format!("Remove prompt {}", suf.name))
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .size(16.0, 16.0)
                        .center()
                        .radius(8.0)
                        .fill(Color::TRANSPARENT)
                        .hover_fill(t.bg_layer_2)
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            s.composer.drafts.suffixes.remove(&dk_rm);
                        })
                        .child(icons::x(10.0, t.fg_tertiary)),
                ),
        );
    }

    r
}

/// Visual stub for the inline Talk column when Talk mode is active and not in typing view.
fn talk_column_stub(cx: &Cx<State>) -> El {
    let t = tok(cx);
    row()
        .key("composer/talk-column-stub")
        .w_full()
        .min_h(44.0)
        .px(8.0)
        .py(8.0)
        .items_center()
        .justify_center()
        .gap(8.0)
        .child(voice_hold::talk_glyph(18.0, t.fg_accent, t.project_carnelian))
        .child(
            text("Talking \u{2014} live voice backend is not yet ported.")
                .font(TextStyle::new(13.0, 400.0).lh(18.0))
                .color(t.fg_secondary),
        )
}
