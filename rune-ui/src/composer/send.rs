//! Complete composer send, steer, interject, flush, parked-skill, parallel-stream,
//! cancel, and queue-control RPC pipeline.
//!
//! Faithfully ports:
//! - `Composer.tsx` (`submit`, `flush`, `sendAsParallelStream`, `stop`, `stopAndHold`, `gesture`)
//! - `lib/drafts.ts` (`openDraftSession`, `sendFirst`, `sendFirstElsewhere`, `sendSkills`)
//! - `lib/outbox.ts` (`hold`, FIFO release on reconnect)
//! - `lib/send-parked.ts` (`sendParked`)
//! - `lib/remote-start.ts` (`useRemoteStart` tracking)

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rune::Tx;

use crate::app::{Route, State, navigate};
use crate::composer::ComposerMode;
use crate::composer::composer_state::{SendAction, interrupt, phase, press};
use crate::composer::drafts::{
    DraftReuse, NEW_CHAT_DRAFT_KEY, QueuedInputItem, build_create_options, with_suffix,
};
use crate::composer::outbox::HeldWrite;
use crate::composer::pastes;
use crate::wire::methods::{
    Cancel, CreateSession, ForkStreamSend, NewSession, QueueDiscardHeld, QueueReleaseHeld,
    SendInput, Steer, UseSkill, UseSkills, Withdraw,
};
use crate::wire::types::{CancelReason, CancelScope};

/// Send-shaped user gesture (`Enter` / button tap vs `Cmd/Ctrl+Enter` / button hold).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerGesture {
    Press,
    Interrupt,
}

/// Generate a unique UUID-v4-formatted client input id without requiring an external `uuid` crate.
pub fn new_client_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let hi = nanos ^ (pid.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let lo = seq.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ (nanos.rotate_left(17));
    // Format as canonical 8-4-4-4-12 UUID v4 layout.
    let a = (hi >> 32) as u32;
    let b = ((hi >> 16) & 0xFFFF) as u16;
    let c = ((hi & 0x0FFF) | 0x4000) as u16;
    let d = (((lo >> 48) & 0x3FFF) | 0x8000) as u16;
    let e = lo & 0xFFFF_FFFF_FFFF;
    format!("{a:08x}-{b:04x}-{c:04x}-{d:04x}-{e:012x}")
}

/// Refocus the composer text editor after a send/action (desktop focus rule, `lib/composer-focus.ts`).
/// Only steals focus when nothing has focus or focus is already inside `"composer/box"`.
pub fn refocus_composer(s: &State, tx: &mut Tx) {
    if !s.composer.auto_focus || s.composer.read_only {
        return;
    }
    let nothing_focused = tx.focused().is_none();
    let inside_composer = tx.focus_within("composer/box");
    if nothing_focused || inside_composer {
        tx.focus("composer/editor", false);
    }
}

/// Derive the active `ComposerMode` from `s.route`.
pub fn active_mode(s: &State) -> ComposerMode {
    match &s.route {
        Route::NewChat | Route::View(_) => ComposerMode::NewChat,
        Route::Session(id) => ComposerMode::Session(id.clone()),
    }
}

/// Route a `Press` or `Interrupt` gesture through `lib/composer-state` to `submit` or `flush`.
pub fn handle_gesture(s: &mut State, gesture: ComposerGesture, tx: &mut Tx) {
    if s.composer.voice.dictating {
        if !s.composer.is_filled(&s.attach) {
            return;
        }
        s.composer.voice.dictating = false;
    }

    let mode = active_mode(s);
    let session = mode.session_id();
    let running = session.is_some() && s.composer.is_running();
    let steers_len = s.composer.live_steers_count();
    let filled = s.composer.is_filled(&s.attach);
    let p = phase(running, steers_len);

    let action = match gesture {
        ComposerGesture::Press => press(p, filled),
        ComposerGesture::Interrupt => interrupt(p, filled),
    };

    match action {
        Some(SendAction::Flush) => {
            if let Some(id) = session.map(str::to_string) {
                flush_queued(s, id, tx);
            }
        }
        Some(SendAction::Interject) => submit(s, mode, true, tx),
        Some(SendAction::Send | SendAction::Steer) => submit(s, mode, false, tx),
        None => {}
    }
}

/// Primary submit entry point (`Composer.tsx` `submit`).
pub fn submit(s: &mut State, mode: ComposerMode, interject: bool, tx: &mut Tx) {
    let draft_key = mode.draft_key().to_string();
    let session = mode.session_id().map(str::to_string);

    // Keep draft store synchronized with the live `TextEdit`.
    let raw_text = s.composer.editor.text.clone();
    s.composer.drafts.set_text(&draft_key, raw_text.clone());

    let line = raw_text.trim().to_string();
    let draft = s.composer.drafts.get(&draft_key);
    let has_skills = session
        .as_deref()
        .is_some_and(|id| !s.composer.drafts.parked_skills_for(id).is_empty());
    let has_held = s.attach.has_held() || !draft.pastes.is_empty();

    if (line.is_empty() && !has_skills && !has_held)
        || s.composer.busy
        || s.composer.is_starting(session.as_deref(), tx.clock())
        || s.attach.is_uploading()
    {
        return;
    }

    // In NewChat mode, honour any temporary send blocker (e.g. target node syncing mesh history).
    if session.is_none() {
        let sel = s.pickers.selection();
        if let Some(reason) = sel.waiting_reason {
            s.composer.status_notice = Some(reason);
            return;
        }
    }

    s.composer.busy = true;
    s.composer.status_notice = None;
    s.composer.send_pulse = s.composer.send_pulse.wrapping_add(1);
    s.composer.send_playing_until = Some(tx.clock() + 1.4);
    s.composer.send_anim_wake_armed = true;
    tx.wake_after_key(
        crate::bg::wake_keys::COMPOSER_SEND_ANIM,
        Duration::from_millis(1400),
    );

    let client_id = draft.unsent.clone().unwrap_or_else(new_client_id);

    // `/skill:<name> [words]` parks a skill on the session (or creates one in NewChat mode).
    if let Some(rest) = line.strip_prefix("/skill:") {
        let mut parts = rest.trim().split_whitespace();
        let Some(skill_name) = parts.next() else {
            s.composer.busy = false;
            s.composer.status_notice = Some("usage: /skill:<name>".to_string());
            return;
        };
        let words = parts.collect::<Vec<_>>().join(" ");
        let skill_name = skill_name.to_string();
        if let Some(sid) = session {
            s.composer.drafts.park_skill(&sid, skill_name);
            s.composer.clear_editor_to(&draft_key, &words);
            s.composer.busy = false;
            refocus_composer(s, tx);
            return;
        }
        start_new_chat_for_skill(s, skill_name, words, tx);
        return;
    }

    // Parked skills in an existing session (`lib/send-parked.ts` `sendParked`).
    if let Some(ref sid) = session
        && has_skills
    {
        let (expanded_attach, mut files) = s.attach.expand_text(&line);
        let expanded_local = pastes::expand(&expanded_attach, &draft.pastes);
        merge_files(&mut files, expanded_local.files);
        let suffix_text = s
            .composer
            .drafts
            .suffixes
            .get(&draft_key)
            .map(|sf| sf.text.as_str());
        let final_words = with_suffix(&expanded_local.text, suffix_text);
        let skills = s.composer.drafts.take_parked_skills(sid);
        let running = s.composer.is_running();

        let sid_owned = sid.clone();
        if running && interject {
            s.rpc.call::<Cancel>(
                (sid_owned.clone(), None, Some(CancelReason::Input), None),
                move |s, res, tx| {
                    if let Err(e) = res {
                        s.composer.busy = false;
                        s.composer.status_notice = Some(format!("{e:?}"));
                        refocus_composer(s, tx);
                        return;
                    }
                    send_parked_rpc(s, sid_owned, draft_key, skills, final_words, files, raw_text);
                },
            );
        } else {
            send_parked_rpc(s, sid_owned, draft_key, skills, final_words, files, raw_text);
        }
        return;
    }

    // Expand pinned ref, held refs, inline `⟦paste n⟧` tokens, and collect files from both
    // `s.attach` (`s.attach.files()`) and any local draft pastes.
    let (expanded_attach, mut files) = s.attach.expand_text(&line);
    let expanded_local = pastes::expand(&expanded_attach, &draft.pastes);
    merge_files(&mut files, expanded_local.files);
    merge_files(&mut files, s.attach.files());

    let suffix_text = s
        .composer
        .drafts
        .suffixes
        .get(&draft_key)
        .map(|sf| sf.text.as_str());
    let body = with_suffix(&expanded_local.text, suffix_text);

    // 70 SEND-NEVER-LOSES: mark draft in-flight with `client_id` before sending.
    s.composer.drafts.mark_sending(&draft_key, client_id.clone());

    // Offline outbox (`lib/outbox.ts`): hold writes while the connection is lost after opening.
    if s.composer.outbox.connection_lost(s.conn) {
        let was_running = session.is_some() && s.composer.is_running();
        if let Some(ref sid) = session
            && was_running
        {
            s.composer.push_optimistic_queued(QueuedInputItem {
                id: client_id.clone(),
                text: body.clone(),
                defer: false,
                held: false,
                files: files.clone(),
            });
            let _ = sid;
        }
        s.composer.outbox.push(HeldWrite {
            id: new_client_id(),
            draft_key: draft_key.clone(),
            preview: if line.is_empty() {
                format!("{} attachment(s)", files.len())
            } else {
                line
            },
            session,
            body,
            files,
            client_id,
            interject,
            was_running,
        });
        let remaining = s.composer.drafts.acked(&draft_key, &raw_text);
        s.attach.clear_held();
        s.composer.editor.replace_text(&remaining);
        s.composer.busy = false;
        refocus_composer(s, tx);
        return;
    }

    match session {
        Some(sid) => {
            let running = s.composer.is_running();
            send_to_existing_session(
                s,
                sid,
                draft_key,
                body,
                files,
                client_id,
                raw_text,
                running,
                interject,
                false,
            );
        }
        None => {
            send_new_chat(s, body, files, client_id, raw_text, false, tx);
        }
    }
}

/// Dispatch all held offline outbox writes in FIFO order once `s.conn == ConnState::Open`.
pub fn drain_outbox(s: &mut State, tx: &mut Tx) {
    let ready = s.composer.outbox.drain_ready();
    for item in ready {
        match item.session {
            Some(sid) => {
                send_to_existing_session(
                    s,
                    sid,
                    item.draft_key,
                    item.body,
                    item.files,
                    item.client_id,
                    item.preview,
                    item.was_running,
                    item.interject,
                    true,
                );
            }
            None => {
                send_new_chat(
                    s,
                    item.body,
                    item.files,
                    item.client_id,
                    item.preview,
                    true,
                    tx,
                );
            }
        }
    }
}

/// Discard all held offline outbox writes for `draft_key`.
pub fn discard_outbox_for(s: &mut State, draft_key: &str) {
    let removed = s.composer.outbox.discard_for(draft_key);
    for item in removed {
        s.composer.remove_queued(&item.client_id);
    }
}

/// Send in `ComposerMode::NewChat`:
/// 1. Check `DraftReuse` from a prior failed remote first send.
/// 2. Otherwise build `CreateSessionOptions` from `s.pickers.selection()`,
///    `s.meta.selected_model()`, and `s.meta.selected_effort()`:
///    - `Some(opts)` -> `CreateSession((opts,))`
///    - `None` -> `NewSession(())`
/// 3. Send the message (`SendInput`) with `files` (`s.attach.files()` + expanded pastes),
///    then `crate::app::navigate(s, Route::Session(id), tx)`!
///    (For a remote engine, navigate immediately per `sendFirstElsewhere` and return to
///    `Route::NewChat` with `DraftReuse` if the first send fails.)
fn send_new_chat(
    s: &mut State,
    body: String,
    files: Vec<String>,
    client_id: String,
    sent_text: String,
    waited: bool,
    tx: &mut Tx,
) {
    let sel = s.pickers.selection();
    if let Some(reason) = sel.waiting_reason {
        s.composer.status_notice = Some(reason);
        s.composer.busy = false;
        return;
    }
    let model = s.meta.selected_model();
    let effort = s.meta.selected_effort();

    let remote_engine = sel.engine.clone();
    let remote_cwd = sel.cwd.clone();
    let remote_machine = remote_engine.clone();

    s.new_chat.opening = true;
    s.pickers.opening = true;

    // Reuse an empty chat left on a remote machine by a failed first send (`lib/drafts.ts` `reuse`).
    if let Some(reuse) = s.composer.drafts.reuse.clone()
        && reuse.input == client_id
        && remote_engine.as_deref() == Some(reuse.engine.as_str())
        && remote_cwd == reuse.cwd
    {
        deliver_first_message(
            s,
            reuse.session,
            body,
            files,
            client_id,
            sent_text,
            waited,
            model,
            effort,
            remote_engine,
            remote_cwd,
            remote_machine,
            tx,
        );
        return;
    }

    match build_create_options(&sel, model.clone(), effort.clone()) {
        Some(opts) => {
            s.rpc.call::<CreateSession>((opts,), move |s, res, tx| {
                match res {
                    Ok(open) => {
                        let id = open.session;
                        deliver_first_message(
                            s,
                            id,
                            body,
                            files,
                            client_id,
                            sent_text,
                            waited,
                            model,
                            effort,
                            remote_engine,
                            remote_cwd,
                            remote_machine,
                            tx,
                        );
                    }
                    Err(err) => {
                        let msg = match remote_machine {
                            Some(m) => format!("Could not start the chat on {m}: {err:?}"),
                            None => format!("{err:?}"),
                        };
                        handle_new_chat_failure(s, waited, &sent_text, client_id, msg, tx);
                    }
                }
            });
        }
        None => {
            s.rpc.call::<NewSession>((), move |s, res, tx| match res {
                Ok(id) => {
                    deliver_first_message(
                        s,
                        id,
                        body,
                        files,
                        client_id,
                        sent_text,
                        waited,
                        model,
                        effort,
                        remote_engine,
                        remote_cwd,
                        remote_machine,
                        tx,
                    );
                }
                Err(err) => {
                    let msg = match remote_machine {
                        Some(m) => format!("Could not start the chat on {m}: {err:?}"),
                        None => format!("{err:?}"),
                    };
                    handle_new_chat_failure(s, waited, &sent_text, client_id, msg, tx);
                }
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver_first_message(
    s: &mut State,
    id: String,
    body: String,
    files: Vec<String>,
    client_id: String,
    sent_text: String,
    waited: bool,
    model: Option<String>,
    effort: Option<String>,
    remote_engine: Option<String>,
    remote_cwd: Option<String>,
    remote_machine: Option<String>,
    tx: &mut Tx,
) {
    let elsewhere = remote_engine.is_some() && remote_machine.is_some();

    if let (Some(_eng), Some(machine)) = (remote_engine.clone(), remote_machine.clone()) {
        // 183 §5.6 (`sendFirstElsewhere`): open the chat immediately while starting on remote.
        s.composer
            .remote_start
            .begin(id.clone(), machine, tx.clock());
        s.composer.drafts.spend_new_chat();
        s.meta
            .seed_session_model(id.clone(), model.clone(), effort.clone());
        navigate(s, Route::Session(id.clone()), tx);
        s.meta.spend_draft_pick();
        s.new_chat.opening = false;
        s.pickers.opening = false;
    }

    let id_for_cb = id.clone();
    let client_id_cb = client_id.clone();

    s.rpc.call::<SendInput>(
        (Some(id), body, files, None, Some(client_id)),
        move |s, res, tx| match res {
            Ok(_) => {
                if !waited {
                    let remaining = s.composer.drafts.acked(NEW_CHAT_DRAFT_KEY, &sent_text);
                    s.attach.clear_held();
                    s.composer.editor.replace_text(&remaining);
                    s.slash.reset();
                }
                s.composer.drafts.spend_once_suffix(NEW_CHAT_DRAFT_KEY);
                s.composer
                    .drafts
                    .carry_suffix(NEW_CHAT_DRAFT_KEY, &id_for_cb);
                s.composer.drafts.spend_new_chat();
                s.composer.status_notice = None;
                s.new_chat.opening = false;
                s.pickers.opening = false;
                if !waited {
                    s.composer.busy = false;
                }
                if !elsewhere {
                    s.meta
                        .seed_session_model(id_for_cb.clone(), model, effort);
                    navigate(s, Route::Session(id_for_cb), tx);
                    s.meta.spend_draft_pick();
                }
                if !waited {
                    refocus_composer(s, tx);
                }
            }
            Err(err) => {
                let err_str = format!("{err:?}");
                s.new_chat.opening = false;
                s.pickers.opening = false;
                if elsewhere {
                    s.composer.remote_start.forget(&id_for_cb);
                    let no_such = err_str.to_ascii_lowercase().contains("no such session");
                    if !no_such
                        && let Some(eng) = remote_engine
                    {
                        s.composer.drafts.reuse = Some(DraftReuse {
                            session: id_for_cb.clone(),
                            engine: eng,
                            cwd: remote_cwd,
                            input: client_id_cb.clone(),
                        });
                    }
                    let machine_name = remote_machine.as_deref().unwrap_or("remote machine");
                    s.composer.status_notice = Some(format!(
                        "{machine_name} did not take the first message ({err_str}). It is back in the box: send again to retry."
                    ));
                    navigate(s, Route::NewChat, tx);
                    if !waited {
                        s.composer.busy = false;
                        refocus_composer(s, tx);
                    }
                } else {
                    // The session exists now: move the unsent draft onto it so Retry lands there.
                    if waited {
                        let restored = s.composer.drafts.restore_failed_held(
                            NEW_CHAT_DRAFT_KEY,
                            &sent_text,
                            pastes::Pastes::new(),
                            client_id_cb,
                        );
                        s.composer.editor.replace_text(&restored);
                    }
                    s.composer.drafts.move_draft(NEW_CHAT_DRAFT_KEY, &id_for_cb);
                    s.composer
                        .drafts
                        .carry_suffix(NEW_CHAT_DRAFT_KEY, &id_for_cb);
                    s.composer.drafts.spend_new_chat();
                    s.composer.status_notice = Some(err_str);
                    if !waited {
                        s.composer.busy = false;
                    }
                    s.meta
                        .seed_session_model(id_for_cb.clone(), model, effort);
                    navigate(s, Route::Session(id_for_cb), tx);
                    s.meta.spend_draft_pick();
                    if !waited {
                        refocus_composer(s, tx);
                    }
                }
            }
        },
    );
}

fn handle_new_chat_failure(
    s: &mut State,
    waited: bool,
    sent_text: &str,
    client_id: String,
    msg: String,
    tx: &mut Tx,
) {
    s.new_chat.opening = false;
    s.pickers.opening = false;
    if waited {
        let restored = s.composer.drafts.restore_failed_held(
            NEW_CHAT_DRAFT_KEY,
            sent_text,
            pastes::Pastes::new(),
            client_id,
        );
        s.composer.editor.replace_text(&restored);
    }
    s.composer.status_notice = Some(msg);
    if !waited {
        s.composer.busy = false;
        refocus_composer(s, tx);
    }
}

#[allow(clippy::too_many_arguments)]
fn send_to_existing_session(
    s: &mut State,
    session: String,
    draft_key: String,
    body: String,
    files: Vec<String>,
    client_id: String,
    sent_text: String,
    running: bool,
    interject: bool,
    waited: bool,
) {
    if running {
        if !waited {
            s.composer.push_optimistic_queued(QueuedInputItem {
                id: client_id.clone(),
                text: body.clone(),
                defer: false,
                held: false,
                files: files.clone(),
            });
        }
        if interject {
            let sid = session.clone();
            s.rpc.call::<Cancel>(
                (sid.clone(), None, Some(CancelReason::Input), None),
                move |s, res, tx| {
                    if let Err(err) = res {
                        s.composer.remove_queued(&client_id);
                        handle_session_send_failure(
                            s,
                            &draft_key,
                            waited,
                            &sent_text,
                            client_id,
                            format!("{err:?}"),
                            tx,
                        );
                        return;
                    }
                    dispatch_steer(s, sid, draft_key, body, files, client_id, sent_text, waited);
                },
            );
        } else {
            dispatch_steer(
                s, session, draft_key, body, files, client_id, sent_text, waited,
            );
        }
    } else {
        let client_id_cb = client_id.clone();
        s.rpc.call::<SendInput>(
            (Some(session), body, files, None, Some(client_id)),
            move |s, res, tx| match res {
                Ok(_) => finish_session_send_ok(s, &draft_key, &sent_text, waited, tx),
                Err(err) => handle_session_send_failure(
                    s,
                    &draft_key,
                    waited,
                    &sent_text,
                    client_id_cb,
                    format!("{err:?}"),
                    tx,
                ),
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_steer(
    s: &mut State,
    session: String,
    draft_key: String,
    body: String,
    files: Vec<String>,
    client_id: String,
    sent_text: String,
    waited: bool,
) {
    let client_id_cb = client_id.clone();
    s.rpc.call::<Steer>(
        (session, body, Some(client_id), files, None),
        move |s, res, tx| match res {
            Ok(_) => finish_session_send_ok(s, &draft_key, &sent_text, waited, tx),
            Err(err) => {
                s.composer.remove_queued(&client_id_cb);
                handle_session_send_failure(
                    s,
                    &draft_key,
                    waited,
                    &sent_text,
                    client_id_cb,
                    format!("{err:?}"),
                    tx,
                );
            }
        },
    );
}

fn finish_session_send_ok(
    s: &mut State,
    draft_key: &str,
    sent_text: &str,
    waited: bool,
    tx: &mut Tx,
) {
    if !waited {
        let remaining = s.composer.drafts.acked(draft_key, sent_text);
        s.attach.clear_held();
        s.composer.editor.replace_text(&remaining);
    }
    s.composer.drafts.spend_once_suffix(draft_key);
    s.composer.status_notice = None;
    if !waited {
        s.composer.busy = false;
        refocus_composer(s, tx);
    }
}

fn handle_session_send_failure(
    s: &mut State,
    draft_key: &str,
    waited: bool,
    sent_text: &str,
    client_id: String,
    msg: String,
    tx: &mut Tx,
) {
    if waited {
        let restored = s.composer.drafts.restore_failed_held(
            draft_key,
            sent_text,
            pastes::Pastes::new(),
            client_id,
        );
        s.composer.editor.replace_text(&restored);
    }
    s.composer.status_notice = Some(msg);
    if !waited {
        s.composer.busy = false;
        refocus_composer(s, tx);
    }
}

/// Send parked skills (`lib/send-parked.ts` + `lib/drafts.ts` `sendSkills`):
/// 1 skill -> `UseSkill`, >1 skills -> `UseSkills`.
fn send_parked_rpc(
    s: &mut State,
    session: String,
    draft_key: String,
    skills: Vec<String>,
    words: String,
    files: Vec<String>,
    sent_text: String,
) {
    let files_opt = if files.is_empty() { None } else { Some(files) };
    if skills.len() == 1 {
        let name = skills.into_iter().next().unwrap_or_default();
        s.rpc.call::<UseSkill>(
            (Some(session), name, words, files_opt),
            move |s, res, tx| match res {
                Ok(_) => finish_session_send_ok(s, &draft_key, &sent_text, false, tx),
                Err(err) => {
                    s.composer.status_notice = Some(format!("{err:?}"));
                    s.composer.busy = false;
                    refocus_composer(s, tx);
                }
            },
        );
    } else {
        s.rpc.call::<UseSkills>(
            (Some(session), skills, words, files_opt),
            move |s, res, tx| match res {
                Ok(_) => finish_session_send_ok(s, &draft_key, &sent_text, false, tx),
                Err(err) => {
                    s.composer.status_notice = Some(format!("{err:?}"));
                    s.composer.busy = false;
                    refocus_composer(s, tx);
                }
            },
        );
    }
}

/// Create a session from NewChat and park `skill_name` on it with `words` (`slash.ts` `draftSkill`).
fn start_new_chat_for_skill(s: &mut State, skill_name: String, words: String, _tx: &mut Tx) {
    let sel = s.pickers.selection();
    let model = s.meta.selected_model();
    let effort = s.meta.selected_effort();
    match build_create_options(&sel, model, effort) {
        Some(opts) => {
            s.rpc.call::<CreateSession>((opts,), move |s, res, tx| {
                s.composer.busy = false;
                match res {
                    Ok(open) => finish_draft_skill(s, open.session, skill_name, words, tx),
                    Err(err) => s.composer.status_notice = Some(format!("{err:?}")),
                }
            });
        }
        None => {
            s.rpc.call::<NewSession>((), move |s, res, tx| {
                s.composer.busy = false;
                match res {
                    Ok(id) => finish_draft_skill(s, id, skill_name, words, tx),
                    Err(err) => s.composer.status_notice = Some(format!("{err:?}")),
                }
            });
        }
    }
}

fn finish_draft_skill(
    s: &mut State,
    id: String,
    skill_name: String,
    words: String,
    tx: &mut Tx,
) {
    s.composer.drafts.park_skill(&id, skill_name);
    s.composer.drafts.carry_suffix(NEW_CHAT_DRAFT_KEY, &id);
    s.composer.drafts.set_text(&id, words.clone());
    s.composer.clear_editor_to(NEW_CHAT_DRAFT_KEY, &words);
    s.composer.drafts.spend_new_chat();
    navigate(s, Route::Session(id), tx);
    refocus_composer(s, tx);
}

/// Flush queued steers when `Cmd/Ctrl+Enter` is pressed with an empty box (`Composer.tsx` `flush`):
/// withdraw each non-held steer, cancel the turn (`CancelReason::Input`), then re-steer them in order.
pub fn flush_queued(s: &mut State, session: String, _tx: &mut Tx) {
    let steers: Vec<QueuedInputItem> = s
        .composer
        .queued
        .iter()
        .filter(|q| !q.held)
        .cloned()
        .collect();
    if steers.is_empty() || s.composer.busy {
        return;
    }
    s.composer.busy = true;
    withdraw_chain(s, session, steers, Vec::new());
}

fn withdraw_chain(
    s: &mut State,
    session: String,
    mut remaining: Vec<QueuedInputItem>,
    mut collected: Vec<(String, Vec<String>)>,
) {
    if remaining.is_empty() {
        let sid = session.clone();
        s.rpc.call::<Cancel>(
            (sid.clone(), None, Some(CancelReason::Input), None),
            move |s, res, tx| {
                if let Err(err) = res {
                    s.composer.busy = false;
                    s.composer.status_notice = Some(format!("{err:?}"));
                    refocus_composer(s, tx);
                    return;
                }
                for (body, files) in collected {
                    let id = new_client_id();
                    s.composer.push_optimistic_queued(QueuedInputItem {
                        id: id.clone(),
                        text: body.clone(),
                        defer: false,
                        held: false,
                        files: files.clone(),
                    });
                    s.rpc
                        .fire::<Steer>((sid.clone(), body, Some(id), files, None));
                }
                s.composer.busy = false;
                refocus_composer(s, tx);
            },
        );
        return;
    }

    let next = remaining.remove(0);
    let sid = session.clone();
    let qid = next.id.clone();
    let files = next.files;
    s.rpc
        .call::<Withdraw>((sid.clone(), qid.clone()), move |s, res, tx| match res {
            Ok(text) => {
                s.composer.remove_queued(&qid);
                collected.push((text, files));
                withdraw_chain(s, sid, remaining, collected);
            }
            Err(err) => {
                s.composer.busy = false;
                s.composer.status_notice = Some(format!("{err:?}"));
                refocus_composer(s, tx);
            }
        });
}

/// Fork a parallel stream from a Log-mode session (`Composer.tsx` `sendAsParallelStream`).
pub fn send_as_parallel_stream(s: &mut State, _tx: &mut Tx) {
    let ComposerMode::Session(session) = active_mode(s) else {
        return;
    };
    if s.composer.busy || s.attach.is_uploading() {
        return;
    }
    if let Some(ref refusal) = s.composer.stream_refusal {
        s.composer.status_notice = Some(refusal.clone());
        return;
    }
    let line = s.composer.editor.text.trim().to_string();
    let draft = s.composer.drafts.get(&session);
    if line.is_empty() && !s.attach.has_held() && draft.pastes.is_empty() {
        return;
    }
    let (expanded_attach, mut files) = s.attach.expand_text(&line);
    let expanded_local = pastes::expand(&expanded_attach, &draft.pastes);
    merge_files(&mut files, expanded_local.files);
    merge_files(&mut files, s.attach.files());
    let suffix_text = s
        .composer
        .drafts
        .suffixes
        .get(&session)
        .map(|sf| sf.text.as_str());
    let body = with_suffix(&expanded_local.text, suffix_text);
    let files_opt = if files.is_empty() { None } else { Some(files) };

    s.composer.busy = true;
    let draft_key = session.clone();
    s.rpc.call::<ForkStreamSend>(
        (session, body, files_opt),
        move |s, res, tx| {
            s.composer.busy = false;
            match res {
                Ok(_stream_id) => {
                    s.composer.clear_editor_to(&draft_key, "");
                    s.attach.clear_held();
                    s.composer.drafts.spend_once_suffix(&draft_key);
                    s.composer.status_notice = None;
                }
                Err(err) => {
                    s.composer.status_notice = Some(format!("{err:?}"));
                }
            }
            refocus_composer(s, tx);
        },
    );
}

/// Cancel the active turn (`CancelScope::Root` or `CancelScope::Tree`).
pub fn cancel_session(
    s: &mut State,
    session: String,
    scope: CancelScope,
    reason: CancelReason,
    hold_queue: bool,
    _tx: &mut Tx,
) {
    let descendants = s.composer.descendants;
    let is_tree = matches!(scope, CancelScope::Tree);
    let hold_arg = if hold_queue { Some(true) } else { None };
    s.rpc.call::<Cancel>(
        (session, Some(scope), Some(reason), hold_arg),
        move |s, res, _tx| match res {
            Ok(_) => {
                if is_tree {
                    s.composer.status_notice = Some(format!(
                        "Stopped {descendants} agent{}",
                        if descendants == 1 { "" } else { "s" }
                    ));
                }
            }
            Err(err) => {
                s.composer.status_notice = Some(format!("{err:?}"));
            }
        },
    );
}

/// "Stop and hold queue": cancels the root turn while keeping queued inputs held.
pub fn stop_and_hold_queue(s: &mut State, session: String, tx: &mut Tx) {
    cancel_session(s, session, CancelScope::Root, CancelReason::Stop, true, tx);
}

/// Withdraw a queued steer; when `into_editor` is true, move its text & files back into the box.
pub fn withdraw_queued(
    s: &mut State,
    session: String,
    input_id: String,
    files: Vec<String>,
    into_editor: bool,
) {
    let qid = input_id.clone();
    s.rpc
        .call::<Withdraw>((session.clone(), input_id), move |s, res, tx| match res {
            Ok(text) => {
                s.composer.remove_queued(&qid);
                if into_editor {
                    s.composer.editor.replace_text(&text);
                    s.composer.drafts.set_text(&session, text);
                    for path in files {
                        s.attach.add_file_path(path.into());
                    }
                    refocus_composer(s, tx);
                }
            }
            Err(err) => {
                s.composer.status_notice = Some(format!("{err:?}"));
            }
        });
}

/// Release one or all held queued inputs (`queue_release_held`).
pub fn release_held_queue(s: &mut State, session: String, ids: Option<Vec<String>>) {
    s.composer.queue_busy = true;
    s.composer.queue_error = None;
    s.rpc
        .call::<QueueReleaseHeld>((session, ids), |s, res, _tx| {
            s.composer.queue_busy = false;
            if let Err(err) = res {
                s.composer.queue_error = Some(format!("{err:?}"));
            }
        });
}

/// Discard one or all held queued inputs (`queue_discard_held`).
pub fn discard_held_queue(s: &mut State, session: String, ids: Option<Vec<String>>) {
    s.composer.queue_busy = true;
    s.composer.queue_error = None;
    s.rpc
        .call::<QueueDiscardHeld>((session, ids), |s, res, _tx| {
            s.composer.queue_busy = false;
            if let Err(err) = res {
                s.composer.queue_error = Some(format!("{err:?}"));
            }
        });
}

fn merge_files(dst: &mut Vec<String>, src: Vec<String>) {
    for f in src {
        if !dst.iter().any(|existing| existing == &f) {
            dst.push(f);
        }
    }
}
