//! Exhaustive transcript message and prompt dispatcher (`Message.tsx`).
//!
//! Dispatches all 28 `EntryKind` variants and all 4 `PromptKind` variants to their respective
//! card/message lanes, renders `Tombstone` when `entry.removed`, wraps removable cards with
//! hover-revealed context removal, and renders inline trailing prompts.
//!
//! Lane: `session-transcript-messages`.
//! React source: `crates/desktop/ui/src/components/chat/Message.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cursor, Cx, El, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::session::{
    CardCtx, Entry, EntryKind, PromptKind, PromptRef, approval_card, ask_card, cells, chrome,
    describe, error_card, harness_cards, message_assistant, message_peer, message_reasoning,
    message_simple, message_tool, message_user, peers, secret_cards, send_card,
};
use crate::theme::{radius, text_px, text_xs, tok, weight};

// ---------------------------------------------------------------------------
// Frozen seam: `view_entry`
// ---------------------------------------------------------------------------

/// Renders one transcript [`Entry`] (handling `entry.removed` tombstones, exhaustive dispatch
/// across all 28 `EntryKind` variants, and any trailing inline [`PromptRef`] cards).
pub fn view_entry(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    prompts: &[PromptRef],
) -> El {
    // Removed rows collapse into a 48 §2.2 Tombstone (except `Moved` notices which stay visible).
    if entry.removed && !matches!(entry.kind, EntryKind::Moved { .. }) {
        return view_tombstone(s, cx, ctx, entry, prompts);
    }

    let body = dispatch_entry_kind(s, cx, ctx, entry, prompts);
    let has_card_remove = !ctx.read_only
        && entry.seq.is_some()
        && matches!(
            entry.kind,
            EntryKind::Tool { .. }
                | EntryKind::Peer { .. }
                | EntryKind::ContactMessage { .. }
                | EntryKind::ContactInbox { .. }
                | EntryKind::File { .. }
                | EntryKind::CellResult { .. }
                | EntryKind::Vision { .. }
        );

    let main = if has_card_remove
        && let Some(seq) = entry.seq
    {
        let t = tok(cx);
        el()
            .key(format!("session/{}/card-wrap/{}", ctx.session_id, entry.id))
            .w_full()
            .min_w(0.0)
            .hover_group()
            .child(body)
            .child(
                el()
                    .pin(Some(6.0), Some(6.0), None, None)
                    .group_opacity(0.0, 1.0)
                    .child(chrome::view_remove_button(
                        &t,
                        format!("session/{}/card-rm/{}", ctx.session_id, entry.id),
                        ctx.session_id,
                        seq,
                        "Remove from context",
                    )),
            )
    } else {
        body
    };

    // Tool cards render their own inline prompts inside `message_tool::view`.
    let render_trailing_prompts =
        !prompts.is_empty() && !matches!(entry.kind, EntryKind::Tool { .. });

    if !render_trailing_prompts {
        return main;
    }

    let mut stack = col()
        .key(format!(
            "session/{}/entry-with-prompts/{}",
            ctx.session_id, entry.id
        ))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(main);

    for p in prompts {
        stack = stack.child(view_prompt(s, cx, ctx, p, None));
    }

    stack
}

/// Exhaustive match over all 28 [`EntryKind`] variants.
fn dispatch_entry_kind(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    prompts: &[PromptRef],
) -> El {
    match &entry.kind {
        EntryKind::User { .. } => message_user::view(s, cx, ctx, entry),
        EntryKind::Assistant { .. } => message_assistant::view(s, cx, ctx, entry),
        EntryKind::Reasoning { .. } => message_reasoning::view(s, cx, ctx, entry),
        EntryKind::Tool { name, .. } => {
            if name == "send_message" || name == "peer_message" {
                send_card::view(s, cx, ctx, entry)
            } else {
                message_tool::view(s, cx, ctx, entry, prompts)
            }
        }
        EntryKind::Peer { .. } => message_peer::view(s, cx, ctx, entry),
        EntryKind::Engine { text: body, level } => view_engine_notice(cx, ctx, entry, body, level),
        EntryKind::Desk { .. }
        | EntryKind::Wake { .. }
        | EntryKind::StreamStart { .. }
        | EntryKind::Resume { .. }
        | EntryKind::Lost { .. }
        | EntryKind::Child { .. }
        | EntryKind::Autoresearch { .. }
        | EntryKind::Moved { .. }
        | EntryKind::EngineRestart { .. }
        | EntryKind::ContactInbox { .. }
        | EntryKind::ContactMessage { .. }
        | EntryKind::ParentView { .. } => harness_cards::view(s, cx, ctx, entry),
        EntryKind::File { .. } => peers::view_contact_file(s, cx, ctx, entry),
        EntryKind::CellResult { .. } => cells::outputs::view_result_card(s, cx, ctx, entry),
        EntryKind::Vision { .. }
        | EntryKind::Info { .. }
        | EntryKind::Compacted { .. }
        | EntryKind::Interrupted { .. }
        | EntryKind::Advisory { .. }
        | EntryKind::SiblingNote { .. }
        | EntryKind::StreamDone { .. } => message_simple::view(s, cx, ctx, entry),
        EntryKind::Error { .. } => error_card::view(s, cx, ctx, entry),
    }
}

/// Renders an `EntryKind::Engine` notice banner (tinted by `level`: warn/error/info).
fn view_engine_notice(
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    body: &str,
    level: &str,
) -> El {
    let t = tok(cx);
    let (bg, border, fg, icon) = match level.to_ascii_lowercase().as_str() {
        "error" | "danger" => (
            t.status_danger_bg,
            t.status_danger_border.alpha(0.45),
            t.status_danger_fg,
            icons::circle_alert(13.0, t.status_danger_fg),
        ),
        "warn" | "warning" => (
            t.status_warning_bg,
            t.status_warning_border.alpha(0.45),
            t.status_warning_fg,
            icons::triangle_alert(13.0, t.status_warning_fg),
        ),
        _ => (
            t.bg_layer_1,
            t.border_subtle,
            t.fg_secondary,
            icons::info(13.0, t.fg_tertiary),
        ),
    };

    row()
        .key(format!(
            "session/{}/engine-notice/{}",
            ctx.session_id, entry.id
        ))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(7.0)
        .radius(radius::MD)
        .fill(bg)
        .border(1.0, border)
        .child(icon)
        .child(
            text(body.trim())
                .font(text_xs(weight::NORMAL))
                .color(fg)
                .wrap()
                .wrap_anywhere()
                .selectable(true)
                .min_w(0.0)
                .grow(1.0),
        )
}

/// Collapsed 48 §2.2 Tombstone for entries removed from model context (`View original` / `Hide original`).
fn view_tombstone(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    prompts: &[PromptRef],
) -> El {
    let t = tok(cx);
    let disc_key = format!("tombstone/{}", entry.id);
    let open = chrome::is_expanded(s, ctx.session_id, &disc_key);
    let sid = ctx.session_id.to_string();
    let k_toggle = disc_key.clone();

    let preview = describe::entry_preview(entry);
    let summary = if preview.trim().is_empty() {
        "Removed from context".to_string()
    } else {
        format!("Removed from context · {preview}")
    };

    let mut root = col()
        .key(format!(
            "session/{}/tombstone/{}",
            ctx.session_id, entry.id
        ))
        .w_full()
        .min_w(0.0)
        .my(4.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .px(12.0)
                .py(7.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1.alpha(0.55))
                .border(1.0, t.border_subtle)
                .child(icons::trash_2(13.0, t.fg_tertiary))
                .child(
                    text(summary)
                        .font(text_xs(weight::NORMAL).italic())
                        .color(t.fg_tertiary)
                        .truncate()
                        .min_w(0.0)
                        .grow(1.0),
                )
                .child(
                    el()
                        .key(format!(
                            "session/{}/tombstone-btn/{}",
                            ctx.session_id, entry.id
                        ))
                        .role("button")
                        .label(if open { "Hide original" } else { "View original" })
                        .px(8.0)
                        .py(3.0)
                        .radius(radius::SM)
                        .hover_fill(t.bg_layer_2)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .child(
                            text(if open { "Hide original" } else { "View original" })
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            chrome::toggle_key(st, &sid, &k_toggle);
                        }),
                ),
        );

    if open {
        let mut ro_ctx = ctx.clone();
        ro_ctx.read_only = true;
        let orig = dispatch_entry_kind(s, cx, &ro_ctx, entry, prompts);
        root = root.child(
            el()
                .key(format!(
                    "session/{}/tombstone-orig/{}",
                    ctx.session_id, entry.id
                ))
                .w_full()
                .min_w(0.0)
                .opacity(0.65)
                .child(orig),
        );
    }

    root
}

// ---------------------------------------------------------------------------
// Frozen seam: `view_prompt`
// ---------------------------------------------------------------------------

/// Dispatches an inline or standalone [`PromptRef`] (`Approval`, `Ask`, `Secret`, `Unlock`),
/// optionally prefixed with a `FromChild` label when forwarded from a subagent.
pub fn view_prompt(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    prompt: &PromptRef,
    from: Option<&str>,
) -> El {
    let t = tok(cx);
    let inner = match prompt.kind {
        PromptKind::Approval => match s.session.approvals.get(&prompt.id) {
            Some(approval) => approval_card::view(s, cx, ctx, approval, from),
            None => el().key(format!(
                "session/{}/prompt-approval-gone/{}",
                ctx.session_id, prompt.id
            )),
        },
        PromptKind::Ask => match s.session.asks.get(&prompt.id) {
            Some(ask) => ask_card::view_pending(s, cx, ctx, ask, from),
            None => el().key(format!(
                "session/{}/prompt-ask-gone/{}",
                ctx.session_id, prompt.id
            )),
        },
        PromptKind::Secret | PromptKind::Unlock => match s.session.secrets.get(&prompt.id) {
            Some(secret) => secret_cards::view_request(s, cx, ctx, secret, from),
            None => el().key(format!(
                "session/{}/prompt-secret-gone/{}",
                ctx.session_id, prompt.id
            )),
        },
    };

    if let Some(child_label) = from.filter(|f| !f.trim().is_empty()) {
        return col()
            .key(format!(
                "session/{}/prompt-from-child/{}",
                ctx.session_id, prompt.id
            ))
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .child(
                row()
                    .items_center()
                    .gap(5.0)
                    .px(4.0)
                    .child(icons::bot(11.0, t.fg_tertiary))
                    .child(
                        text(format!("From subagent · {child_label}"))
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_tertiary),
                    ),
            )
            .child(inner);
    }

    inner
}
