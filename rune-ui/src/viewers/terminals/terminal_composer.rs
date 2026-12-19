//! Docked terminal composer for live node terminals.
//!
//! Ports `crates/desktop/ui/src/components/cloud/TerminalComposer.tsx`:
//! a terminal is never a chat session or a job — this composer only starts or messages
//! agent sessions on the terminal's engine (`steer` if running, else `send_input`).

use rune::{
    Color, Cursor, Cx, El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, spacer, text, text_input,
};

use crate::app::{Route, State};
use crate::icons;
use crate::library::router::ViewHost;
use crate::status::NoticeKind;
use crate::theme::{radius, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::methods;
use crate::wire::types::Delivery;

use super::composer_model::{
    create_session_options_for_terminal, sessions_for_engine, terminal_composer_placeholder,
    terminal_composer_ref, with_terminal_attachment,
};
use super::store;

/// Live assistant reply preview displayed above the docked terminal composer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerReply {
    pub session_id: String,
    pub text: String,
    pub streaming: bool,
}

/// Update streaming reply preview when an `AgentEvent::TextDelta` arrives for a bound session.
pub fn on_text_delta(s: &mut State, session_id: &str, delta: &str) {
    if delta.is_empty() {
        return;
    }
    for reply in s.viewers.terminals.composer_reply.values_mut() {
        if reply.session_id == session_id && reply.streaming {
            reply.text.push_str(delta);
            if reply.text.len() > 2_400 {
                let drop_at = reply.text.len() - 2_400;
                let cut = reply
                    .text
                    .char_indices()
                    .find(|(idx, _)| *idx >= drop_at)
                    .map(|(idx, _)| idx)
                    .unwrap_or(0);
                reply.text.drain(..cut);
            }
        }
    }
}

/// Mark reply streaming complete when `AgentEvent::TurnFinished` arrives.
pub fn on_turn_finished(s: &mut State, session_id: &str) {
    for reply in s.viewers.terminals.composer_reply.values_mut() {
        if reply.session_id == session_id {
            reply.streaming = false;
        }
    }
}

/// Full docked composer for a live node terminal (`/terminal/:engine/:shell`), porting
/// `TerminalComposer.tsx` (collapsible glass pill, session selector scoped to the machine,
/// reply preview bubble, and session send via `steer`/`send_input`).
pub fn view_for_node(
    s: &State,
    cx: &mut Cx<State>,
    engine: &str,
    shell: &str,
    title: &str,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let term_key = store::terminal_key(engine, shell);
    let prefs = s
        .viewers
        .terminals
        .terminal_prefs
        .get(&term_key)
        .cloned()
        .unwrap_or_default();

    let self_engine = s
        .pickers
        .mesh
        .as_ref()
        .map(|m| m.self_id.as_str())
        .unwrap_or("");
    let machine_name = store::node_display_name(s, engine);
    let sessions = sessions_for_engine(&s.sidebar.store.sessions, engine, self_engine);
    let selected_session = prefs
        .session_id
        .as_deref()
        .and_then(|sid| sessions.iter().find(|sess| sess.id == sid).copied());

    // Collapsed pill state (`TerminalComposer.tsx` collapsed mode).
    if prefs.collapsed {
        let pill_label = selected_session
            .map(|sess| {
                if sess.title.trim().is_empty() {
                    sess.id.clone()
                } else {
                    sess.title.clone()
                }
            })
            .unwrap_or_else(|| format!("Ask about {machine_name}"));
        let tk = term_key.clone();
        return row()
            .key(format!("term-composer/collapsed/{term_key}"))
            .w_full()
            .justify_center()
            .px(12.0)
            .py(8.0)
            .child(
                row()
                    .key(format!("term-composer/expand/{term_key}"))
                    .items_center()
                    .gap(6.0)
                    .px(12.0)
                    .py(6.0)
                    .radius(radius::FULL)
                    .fill(t.lg_composer_base.alpha(0.92))
                    .border(1.0, t.border_default)
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        let p = s
                            .viewers
                            .terminals
                            .terminal_prefs
                            .entry(tk.clone())
                            .or_default();
                        p.collapsed = false;
                        tx.instant();
                    })
                    .child(icons::sparkles(13.0, t.fg_accent))
                    .child(
                        text(pill_label)
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary)
                            .max_lines(1),
                    )
                    .child(icons::chevron_up(13.0, t.fg_tertiary)),
            );
    }

    let editor = s
        .viewers
        .terminals
        .composer_editors
        .get(&term_key)
        .cloned()
        .unwrap_or_default();
    let busy = s.viewers.terminals.composer_busy.contains(&term_key);
    let reply = s.viewers.terminals.composer_reply.get(&term_key);
    let menu_open = s
        .viewers
        .terminals
        .composer_session_menu
        .as_deref()
        == Some(term_key.as_str());
    let empty = editor.text.trim().is_empty();

    let mut stack = col()
        .key(format!("term-composer/dock/{term_key}"))
        .w_full()
        .max_w(720.0)
        .gap(6.0);

    // 1. Live reply preview bubble (when a session has replied or is streaming).
    if let Some(rep) = reply
        && (!rep.text.trim().is_empty() || rep.streaming)
    {
        let rep_sid = rep.session_id.clone();
        let rep_sid_open = rep.session_id.clone();
        let tk_dismiss = term_key.clone();
        let preview_text = if rep.text.trim().is_empty() {
            "Thinking…".to_owned()
        } else {
            rep.text.trim().to_owned()
        };
        let open_session_btn = button_with(
            cx,
            vec![
                icons::external_link(11.0, t.fg_secondary),
                text("Open session")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("term-composer/reply-open/{term_key}"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            crate::app::navigate(s, Route::Session(rep_sid_open.clone()), tx);
        });

        let dismiss_btn = button_with(
            cx,
            vec![icons::x(12.0, t.fg_tertiary)],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("term-composer/reply-dismiss/{term_key}"))
                .has_svg(true),
        )
        .help("Dismiss preview")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.viewers.terminals.composer_reply.remove(&tk_dismiss);
            tx.instant();
        });

        stack = stack.child(
            col()
                .key(format!("term-composer/reply/{term_key}/{rep_sid}"))
                .w_full()
                .gap(4.0)
                .px(12.0)
                .py(8.0)
                .radius(radius::MD)
                .fill(t.bg_layer_1.alpha(0.95))
                .border(1.0, t.border_default)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .gap(6.0)
                        .child(if rep.streaming {
                            icons::loader_2(12.0, t.fg_accent)
                        } else {
                            icons::bot(12.0, t.fg_secondary)
                        })
                        .child(
                            text(if rep.streaming {
                                "Replying…"
                            } else {
                                "Latest reply"
                            })
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_secondary),
                        )
                        .child(spacer())
                        .child(open_session_btn)
                        .child(dismiss_btn),
                )
                .child(
                    text(preview_text)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_primary)
                        .max_lines(4),
                ),
        );
    }

    // 2. Session picker popover list (when open above the card).
    if menu_open {
        let tk_new = term_key.clone();
        let mut menu_rows = col()
            .key(format!("term-composer/session-menu/{term_key}"))
            .w_full()
            .max_h(220.0)
            .scroll(ScrollSpec::default())
            .gap(2.0)
            .padding(6.0)
            .radius(radius::MD)
            .fill(t.bg_elevated)
            .border(1.0, t.border_default)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px(8.0)
                    .py(4.0)
                    .child(
                        text(format!("Sessions on {machine_name}"))
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_tertiary),
                    ),
            )
            .child(
                row()
                    .key(format!("term-composer/session-opt-new/{term_key}"))
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(if selected_session.is_none() {
                        t.bg_layer_2
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        let p = s
                            .viewers
                            .terminals
                            .terminal_prefs
                            .entry(tk_new.clone())
                            .or_default();
                        p.session_id = None;
                        s.viewers.terminals.composer_session_menu = None;
                        tx.instant();
                    })
                    .child(icons::plus(13.0, t.fg_accent))
                    .child(
                        text("New session")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary),
                    ),
            );

        for sess in sessions.iter().take(24) {
            let is_sel = selected_session.is_some_and(|cur| cur.id == sess.id);
            let tk_pick = term_key.clone();
            let sid = sess.id.clone();
            let label = if sess.title.trim().is_empty() {
                sess.id.clone()
            } else {
                sess.title.clone()
            };
            menu_rows = menu_rows.child(
                row()
                    .key(format!("term-composer/session-opt/{term_key}/{}", sess.id))
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(if is_sel {
                        t.bg_layer_2
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        let p = s
                            .viewers
                            .terminals
                            .terminal_prefs
                            .entry(tk_pick.clone())
                            .or_default();
                        p.session_id = Some(sid.clone());
                        s.viewers.terminals.composer_session_menu = None;
                        tx.instant();
                    })
                    .child(if is_sel {
                        icons::check(12.0, t.fg_accent)
                    } else {
                        icons::bot(12.0, t.fg_tertiary)
                    })
                    .child(
                        text(label)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_primary)
                            .max_lines(1),
                    ),
            );
        }

        stack = stack.child(menu_rows);
    }

    // 3. Top strip inside composer card: Session selector + Open bound session + Collapse.
    let tk_menu = term_key.clone();
    let session_label = selected_session
        .map(|sess| {
            if sess.title.trim().is_empty() {
                sess.id.clone()
            } else {
                sess.title.clone()
            }
        })
        .unwrap_or_else(|| "New session".to_owned());
    let session_chip = row()
        .key(format!("term-composer/session-chip/{term_key}"))
        .items_center()
        .gap(4.0)
        .px(8.0)
        .py(3.0)
        .radius(radius::SM)
        .fill(t.bg_layer_2.alpha(0.55))
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if s.viewers.terminals.composer_session_menu.as_deref() == Some(tk_menu.as_str()) {
                s.viewers.terminals.composer_session_menu = None;
            } else {
                s.viewers.terminals.composer_session_menu = Some(tk_menu.clone());
            }
            tx.instant();
        })
        .child(
            text(session_label)
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .max_lines(1),
        )
        .child(icons::chevron_down(11.0, t.fg_tertiary));

    let open_bound_session_btn = selected_session.map(|sess| {
        let sid = sess.id.clone();
        button_with(
            cx,
            vec![icons::external_link(11.0, t.fg_tertiary)],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("term-composer/open-bound/{term_key}"))
                .has_svg(true),
        )
        .help("Open bound session")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            crate::app::navigate(s, Route::Session(sid.clone()), tx);
        })
    });

    let tk_collapse = term_key.clone();
    let collapse_btn = button_with(
        cx,
        vec![icons::chevron_down(13.0, t.fg_tertiary)],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("term-composer/collapse/{term_key}"))
            .has_svg(true),
    )
    .help("Collapse composer")
    .on_press(move |s: &mut State, tx: &mut Tx| {
        let p = s
            .viewers
            .terminals
            .terminal_prefs
            .entry(tk_collapse.clone())
            .or_default();
        p.collapsed = true;
        s.viewers.terminals.composer_session_menu = None;
        tx.instant();
    });

    let top_bar = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .child(session_chip)
        .children(open_bound_session_btn)
        .child(spacer())
        .child(collapse_btn);

    // 4. Multiline text input + send button (session send only).
    let placeholder =
        terminal_composer_placeholder(selected_session.map(|s| s.title.as_str()), &machine_name);

    let tk_edit = term_key.clone();
    let tk_change = term_key.clone();
    let tk_keys = term_key.clone();
    let eng_keys = engine.to_owned();
    let shell_keys = shell.to_owned();
    let title_keys = title.to_owned();
    let host_keys = host.clone();

    let input_el = text_input(&editor, text_sm(weight::NORMAL))
        .key(format!("term-composer/input/{term_key}"))
        .label("Message about terminal")
        .w_full()
        .min_w(0.0)
        .min_h(32.0)
        .max_h(136.0)
        .px(4.0)
        .py(4.0)
        .color(t.fg_primary)
        .placeholder(placeholder, t.fg_tertiary)
        .read_only(busy)
        .reveal_caret_on_focus(true)
        .on_edit(move |s: &mut State| {
            s.viewers
                .terminals
                .composer_editors
                .entry(tk_edit.clone())
                .or_default()
        })
        .on_input_change(move |s: &mut State, _tx: &mut Tx| {
            if let Some(ed) = s.viewers.terminals.composer_editors.get(&tk_change) {
                s.viewers.terminals.composer_draft = ed.text.clone();
            }
        })
        .on_key_preview(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            handle_session_keys(
                s,
                &tk_keys,
                &eng_keys,
                &shell_keys,
                &title_keys,
                &host_keys,
                ev,
                tx,
            )
        });

    let tk_send = term_key.clone();
    let eng_send = engine.to_owned();
    let shell_send = shell.to_owned();
    let title_send = title.to_owned();
    let host_send = host.clone();
    let send_disabled = empty || busy;

    let send_btn = button_with(
        cx,
        vec![if busy {
            icons::loader_2(14.0, t.fg_tertiary)
        } else {
            icons::arrow_up(
                14.0,
                if send_disabled {
                    t.fg_tertiary
                } else {
                    t.primary_foreground
                },
            )
        }],
        ButtonProps::new(
            if send_disabled {
                ButtonVariant::Ghost
            } else {
                ButtonVariant::Default
            },
            ButtonSize::IconSm,
        )
        .key(format!("term-composer/send/{term_key}"))
        .disabled(send_disabled)
        .has_svg(true),
    )
    .help("Send message (Enter)")
    .on_press(move |s: &mut State, tx: &mut Tx| {
        send_terminal_message(s, &tk_send, &eng_send, &shell_send, &title_send, &host_send, tx);
    });

    let composer_card = col()
        .key(format!("term-composer/card/{term_key}"))
        .w_full()
        .gap(6.0)
        .px(12.0)
        .py(8.0)
        .radius(radius::LG)
        .fill(t.lg_composer_base.alpha(0.94))
        .border(1.0, t.border_default)
        .child(top_bar)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_end()
                .gap(8.0)
                .child(el().grow(1.0).min_w(0.0).child(input_el))
                .child(send_btn),
        );

    stack = stack.child(composer_card);

    row()
        .key(format!("term-composer/wrap/{term_key}"))
        .w_full()
        .justify_center()
        .px(12.0)
        .pb(10.0)
        .pt(6.0)
        .child(stack)
}

/// Handle `Enter` (send) in the docked terminal session composer (`Shift+Enter` inserts a newline).
#[allow(clippy::too_many_arguments)]
fn handle_session_keys(
    s: &mut State,
    term_key: &str,
    engine: &str,
    shell: &str,
    title: &str,
    host: &ViewHost,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if ev.mods.cmd || ev.mods.logo || ev.mods.ctrl || ev.mods.alt {
        return false;
    }
    if ev.key == Key::Enter && !ev.mods.shift {
        send_terminal_message(s, term_key, engine, shell, title, host, tx);
        return true;
    }
    false
}

/// Send a message to the bound (or newly created) agent session on this terminal's engine,
/// prepending `[attached terminal …]` and registering `terminal_watch` (`TerminalComposer.tsx`).
fn send_terminal_message(
    s: &mut State,
    term_key: &str,
    engine: &str,
    shell: &str,
    title: &str,
    _host: &ViewHost,
    tx: &mut Tx,
) {
    if s.viewers.terminals.composer_busy.contains(term_key) {
        return;
    }
    let raw = s
        .viewers
        .terminals
        .composer_editors
        .get(term_key)
        .map(|e| e.text.clone())
        .unwrap_or_default();
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }

    if let Some(ed) = s.viewers.terminals.composer_editors.get_mut(term_key) {
        ed.replace_text("");
        ed.set_caret(0);
    }
    s.viewers
        .terminals
        .composer_busy
        .insert(term_key.to_owned());

    let attachment_ref = terminal_composer_ref(engine, shell, title);
    let body = with_terminal_attachment(&trimmed, &attachment_ref);

    let prefs = s
        .viewers
        .terminals
        .terminal_prefs
        .get(term_key)
        .cloned()
        .unwrap_or_default();
    let self_engine = s
        .pickers
        .mesh
        .as_ref()
        .map(|m| m.self_id.clone())
        .unwrap_or_default();
    let remote_eng = store::remote_engine_arg(s, engine);

    let tk = term_key.to_owned();
    let eng_owned = engine.to_owned();
    let shell_owned = shell.to_owned();

    if let Some(existing_sid) = prefs.session_id.clone().filter(|id| !id.is_empty()) {
        // Check if session is currently running to decide `steer` vs `send_input`.
        let is_running = s
            .sidebar
            .store
            .sessions
            .iter()
            .find(|sess| sess.id == existing_sid)
            .is_some_and(|sess| sess.running);
        dispatch_message_to_session(
            s,
            &tk,
            &existing_sid,
            &shell_owned,
            remote_eng,
            body,
            is_running,
        );
    } else {
        // Probe `shell_cwd` first, then `create_session` on the terminal's engine, then send.
        let model = prefs.model.clone();
        let effort = prefs.effort.clone();
        let remote_for_cwd = remote_eng.clone();
        s.rpc.call::<methods::ShellCwd>(
            (shell_owned.clone(), remote_for_cwd),
            move |s, cwd_res, _tx| {
                let cwd = cwd_res.ok().flatten();
                let opts = create_session_options_for_terminal(
                    &eng_owned,
                    &self_engine,
                    cwd.as_deref(),
                    model.as_deref(),
                    effort.as_deref(),
                    None,
                );
                let tk2 = tk.clone();
                let shell2 = shell_owned.clone();
                let remote2 = remote_eng.clone();
                let body2 = body.clone();
                s.rpc
                    .call::<methods::CreateSession>((opts,), move |s, create_res, _tx| match create_res
                    {
                        Ok(opened) => {
                            let sid = opened.session;
                            let p = s
                                .viewers
                                .terminals
                                .terminal_prefs
                                .entry(tk2.clone())
                                .or_default();
                            p.session_id = Some(sid.clone());
                            dispatch_message_to_session(
                                s, &tk2, &sid, &shell2, remote2, body2, false,
                            );
                        }
                        Err(err) => {
                            s.viewers.terminals.composer_busy.remove(&tk2);
                            store::notify(
                                s,
                                NoticeKind::Error,
                                format!("Could not start session: {}", err.message),
                            );
                        }
                    });
            },
        );
    }

    tx.instant();
}

/// Register `terminal_watch` (best-effort) and send `steer` / `send_input` to `session_id`.
fn dispatch_message_to_session(
    s: &mut State,
    term_key: &str,
    session_id: &str,
    shell: &str,
    remote_engine: Option<String>,
    body: String,
    is_running: bool,
) {
    if s.rpc.supports_query(&["terminal_watch"]) {
        s.rpc.call::<methods::TerminalWatch>(
            (
                shell.to_owned(),
                session_id.to_owned(),
                "owner".to_owned(),
                true,
                remote_engine,
            ),
            |_s, _res, _tx| {},
        );
    }

    s.viewers.terminals.composer_reply.insert(
        term_key.to_owned(),
        ComposerReply {
            session_id: session_id.to_owned(),
            text: String::new(),
            streaming: true,
        },
    );

    let tk = term_key.to_owned();
    let sid = session_id.to_owned();
    if is_running {
        s.rpc.call::<methods::Steer>(
            (sid.clone(), body, None, Vec::new(), Some(Delivery::Steer)),
            move |s, res, _tx| {
                s.viewers.terminals.composer_busy.remove(&tk);
                if let Err(err) = res {
                    s.viewers.terminals.composer_reply.remove(&tk);
                    store::notify(s, NoticeKind::Error, err.message);
                }
            },
        );
    } else {
        s.rpc.call::<methods::SendInput>(
            (Some(sid.clone()), body, Vec::new(), None, None),
            move |s, res, _tx| {
                s.viewers.terminals.composer_busy.remove(&tk);
                if let Err(err) = res {
                    s.viewers.terminals.composer_reply.remove(&tk);
                    store::notify(s, NoticeKind::Error, err.message);
                }
            },
        );
    }
}
