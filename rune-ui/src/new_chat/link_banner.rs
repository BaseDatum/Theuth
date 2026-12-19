//! Port of `LinkBanner`, `LinkFailureBanner`, and `FailureText` from
//! `crates/desktop/ui/src/components/link/LinkFailure.tsx`.

use rune::{Color, Cursor, Cx, El, TextStyle, Tx, col, el, row, text};

use crate::app::State;
use crate::new_chat::node_update_banner::node_update_banner;
use crate::rpc::ConnState;
use crate::theme::tok;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFailureKind {
    EngineOffline,
    StalePairing,
    EngineFull,
    Revoked,
    EngineGone,
    HubMoved,
    QueueFull,
    Idle,
    RateLimited,
    Unreachable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFailureAction {
    Repair,
}

/// Named failure of a remote link engine's socket (mirrors `LinkFailure` in `lib/link-status.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkFailure {
    pub kind: LinkFailureKind,
    pub title: String,
    pub detail: String,
    pub action: Option<LinkFailureAction>,
}

/// Renders a `LinkFailure` in compact one-line strip form (`compact = true`) or stacked card form.
/// Mirrors `FailureText` in `LinkFailure.tsx`.
pub fn failure_text(f: &LinkFailure, compact: bool, cx: &Cx<State>) -> El {
    let t = tok(cx);

    let repair_btn = (f.action == Some(LinkFailureAction::Repair)).then(|| {
        if compact {
            el().key("new-chat/link-repair")
                .role("button")
                .label("Re-pair")
                .focusable(true)
                .focus_on_press()
                .press_on_return()
                .cursor(Cursor::Pointer)
                .fill(Color::TRANSPARENT)
                .hover_brightness(0.85)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.new_chat.status_notice =
                        Some("Device re-pairing is not ported in this surface yet.".to_owned());
                })
                .child(
                    text("Re-pair")
                        .font(TextStyle::new(13.0, 500.0).lh(18.0))
                        .color(t.primary),
                )
        } else {
            el().key("new-chat/link-repair")
                .role("button")
                .label("Re-pair")
                .focusable(true)
                .focus_on_press()
                .press_on_return()
                .cursor(Cursor::Pointer)
                .min_h(44.0)
                .px(12.0)
                .center()
                .radius(t.radius - 2.0)
                .fill(t.secondary)
                .hover_fill(t.secondary.alpha(0.8))
                .press_fill(t.accent)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.new_chat.status_notice =
                        Some("Device re-pairing is not ported in this surface yet.".to_owned());
                })
                .child(
                    text("Re-pair")
                        .font(TextStyle::new(14.0, 500.0).lh(20.0))
                        .color(t.secondary_foreground),
                )
        }
    });

    if compact {
        let mut line = row()
            .flex_wrap()
            .items_baseline()
            .gaps(2.0, 8.0)
            .child(
                text(format!("{}.", f.title))
                    .font(TextStyle::new(12.0, 400.0).lh(16.0))
                    .color(t.status_warning_fg),
            )
            .child(
                text(f.detail.clone())
                    .font(TextStyle::new(12.0, 400.0).lh(16.0))
                    .color(t.foreground)
                    .shrink()
                    .wrap(),
            );
        if let Some(btn) = repair_btn {
            line = line.child(btn);
        }
        line
    } else {
        let mut block = col()
            .w_full()
            .gap(8.0)
            .child(
                text(f.title.clone())
                    .font(TextStyle::new(16.0, 400.0).lh(24.0))
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            )
            .child(
                text(f.detail.clone())
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            );
        if let Some(btn) = repair_btn {
            block = block.child(row().w_full().justify_end().child(btn));
        }
        block
    }
}

fn link_failure_banner(s: &State, cx: &Cx<State>) -> Option<El> {
    let t = tok(cx);
    let updating = s.new_chat.node_update.is_some();

    if let Some(f) = &s.new_chat.link_failure {
        if updating {
            return None;
        }
        return Some(
            col()
                .key("new-chat/link-failure-banner")
                .role("status")
                .w_full()
                .max_w(768.0)
                .px(16.0)
                .py(4.0)
                .child(failure_text(f, true, cx)),
        );
    }

    // Local engine drop: quiet "Reconnecting…" strip while the socket is not Open.
    let down = !matches!(s.conn, ConnState::Open);
    if down && !updating {
        return Some(
            col()
                .key("new-chat/link-reconnecting")
                .role("status")
                .w_full()
                .max_w(768.0)
                .px(16.0)
                .py(4.0)
                .child(
                    text("Reconnecting…")
                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                        .color(t.fg_tertiary),
                ),
        );
    }

    None
}

/// Strip under the chat header while the engine is updating or its socket is down/failing.
/// Mirrors `LinkBanner` in `LinkFailure.tsx`.
pub fn link_banner(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let update = node_update_banner(s, cx);
    let failure = link_failure_banner(s, cx);
    if update.is_none() && failure.is_none() {
        return None;
    }

    let mut stack = col().key("new-chat/link-banner").w_full().items_center();
    if let Some(u) = update {
        stack = stack.child(u);
    }
    if let Some(f) = failure {
        stack = stack.child(f);
    }
    Some(stack)
}
