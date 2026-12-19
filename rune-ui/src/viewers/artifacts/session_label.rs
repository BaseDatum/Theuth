//! Clickable source session pill and label resolution for artifacts.
//!
//! Ports `crates/desktop/ui/src/components/artifacts/sessionLabel.ts` and the session
//! navigation link in `Viewer.tsx`.
//!
//! Owned by lane `viewer-artifacts`.

use rune::{Cursor, Cx, El, Tx, col, el, row, text};

use crate::app::{Route, State};
use crate::icons;
use crate::panes::PopoutTarget;
use crate::panes::lib_popout::{is_popout_window, open_popout};
use crate::theme::{radius, sp, text_xs, tok, weight};
use crate::ui::tooltip;
use crate::wire::types::SessionSummary;

/// Fixed UUID used by the engine for standalone exported artifacts not tied to a chat.
pub const EXPORT_SESSION: &str = "00000000-0000-0000-0000-000000000000";

/// Returns `true` if `session_id` represents the synthetic Exports bucket or is empty.
#[inline]
pub fn is_export_session(session_id: &str) -> bool {
    session_id.is_empty() || session_id == EXPORT_SESSION
}

/// Format a session's display name matching `chatName(s)` in `lib/attach.ts`.
pub fn chat_name(sess: &SessionSummary) -> String {
    let trimmed = sess.title.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    let date_prefix = sess
        .created_at
        .split('T')
        .next()
        .map(str::trim)
        .filter(|d| !d.is_empty());
    match date_prefix {
        Some(d) => format!("Untitled chat · {d}"),
        None => "Untitled chat".to_owned(),
    }
}

/// Resolve an artifact's owning session id to a human-readable label.
///
/// Mirrors `sessionLabel(id, sessions)` in `components/artifacts/sessionLabel.ts`:
/// - `EXPORT_SESSION` → `"Exports"`
/// - known session in `sessions` → `chat_name(sess)`
/// - otherwise → `"Unknown chat"`
pub fn label_for_session(session_id: &str, sessions: &[SessionSummary]) -> String {
    if session_id == EXPORT_SESSION {
        return "Exports".to_owned();
    }
    if session_id.is_empty() {
        return "Unknown chat".to_owned();
    }
    if let Some(sess) = sessions.iter().find(|x| x.id == session_id) {
        return chat_name(sess);
    }
    "Unknown chat".to_owned()
}

/// Navigate to a chat session (or open it in a secondary chat window if currently inside a
/// solo popout window).
pub fn open_session(s: &mut State, session_id: String, in_popout: bool, tx: &mut Tx) {
    if is_export_session(&session_id) {
        return;
    }
    if in_popout {
        open_popout(s, PopoutTarget::Session(session_id), tx);
    } else {
        crate::app::navigate(s, Route::Session(session_id), tx);
    }
}

/// Frozen seam (`CONTRACT.md`): clickable source session pill for an artifact header or row.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let in_popout = is_popout_window(cx);
    view_with_tok(s, t, in_popout, session_id)
}

/// Clickable source session pill usable inside `El::virtual_rows` where `Cx` is unavailable.
pub fn view_with_tok(s: &State, t: &'static crate::theme::Tok, in_popout: bool, session_id: &str) -> El {
    let label = label_for_session(session_id, &s.sidebar.store.sessions);
    let clickable = !is_export_session(session_id);

    let pill = row()
        .key(format!("artifact:session-pill:{session_id}"))
        .items_center()
        .gap(sp(1.0))
        .h(22.0)
        .px(sp(2.0))
        .max_w(200.0)
        .shrink_by(0.0)
        .radius(radius::FULL)
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_1)
        .child(
            el().shrink_by(0.0).child(icons::message_square(
                11.0,
                if clickable {
                    t.fg_secondary
                } else {
                    t.fg_tertiary
                },
            )),
        )
        .child(
            text(label.clone())
                .font(text_xs(weight::NORMAL))
                .color(if clickable {
                    t.fg_secondary
                } else {
                    t.fg_tertiary
                })
                .truncate()
                .min_w(0.0),
        );

    if clickable {
        let sid = session_id.to_owned();
        let btn = pill
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_2)
            .focusable(true)
            .press_on_return()
            .label(format!("Open source chat {label}"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                open_session(s, sid.clone(), in_popout, tx);
            });
        tooltip(btn, format!("Open chat: {label}"))
    } else {
        tooltip(pill, label)
    }
}

/// Compact inline link rendered inside the `Details` side-rail table (`Viewer.tsx:983`).
pub fn inline_link(s: &State, cx: &Cx<State>, key: &str, session_id: &str) -> El {
    let t = tok(cx);
    let label = label_for_session(session_id, &s.sidebar.store.sessions);
    let clickable = !is_export_session(session_id);
    let in_popout = is_popout_window(cx);

    if clickable {
        let sid = session_id.to_owned();
        let link = col()
            .key(format!("{key}:session-link"))
            .w_full()
            .min_w(0.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .hover_brightness(0.82)
            .child(
                text(label.clone())
                    .w_full()
                    .min_w(0.0)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_accent)
                    .wrap(),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                open_session(s, sid.clone(), in_popout, tx);
            });
        tooltip(link, format!("Open chat: {label}"))
    } else {
        text(label)
            .key(format!("{key}:session-static"))
            .w_full()
            .min_w(0.0)
            .font(text_xs(weight::NORMAL))
            .color(t.fg_primary)
            .wrap()
    }
}
