//! All 14 harness & lifecycle transcript cards (`HarnessCards.tsx`):
//! `AutoresearchCard`, `BroadcastCard`, `ChildLostCard`, `ChildStateCard`,
//! `ContactInboxCard`, `ContactMessageCard`, `DeskCard`, `EngineCard`,
//! `EngineRestartCard`, `MovedCard`, `ParentViewCard`, `ResumeCard`,
//! `StreamStartCard`, `WakeCard`, and `AnomalyCard`.
//!
//! Every variant uses its distinct Lucide/theuth icon and mineral/semantic `Tok` accent
//! (zero hardcoded hex literals).
//!
//! Lane: `session-peers-harness`.
//! React source: `crates/desktop/ui/src/components/chat/HarnessCards.tsx`.

#![allow(dead_code)]

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};
use serde_json::Value;

use crate::app::{Route, State, navigate};
use crate::composer_meta::money::{ago, fmt_bytes, now_ms};
use crate::icons;
use crate::session::message_peer::{
    chip, clock_el, first_line, is_expanded, markdown_el, neutral_chip, short_id, toggle_expanded,
};
use crate::session::{CardCtx, Entry, EntryKind};
use crate::theme::{Tok, radius, text_px, text_xs_mono, tok, weight};

// ---------------------------------------------------------------------------
// Shared harness card shell + disclosure helpers
// ---------------------------------------------------------------------------

fn harness_shell(t: &Tok, key: impl Into<String>, accent: Color) -> El {
    col()
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .gap(7.0)
        .px(16.0)
        .py(12.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 0.0, 2.5], accent)
}

fn entry_clock(entry: &Entry) -> String {
    if entry.ts_ms > 0 {
        ago(entry.ts_ms, now_ms())
    } else {
        String::new()
    }
}

/// Clickable child/parent session chip that navigates directly to `Route::Session(session_id)`.
fn session_link_chip(
    t: &Tok,
    key: impl Into<String>,
    session_id: String,
    label: String,
    accent: Color,
) -> El {
    row()
        .key(key.into())
        .items_center()
        .gap(4.0)
        .px(7.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(accent.alpha(0.14))
        .border(1.0, accent.alpha(0.32))
        .hover_fill(accent.alpha(0.24))
        .press_fill(accent.alpha(0.32))
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            navigate(s, Route::Session(session_id.clone()), tx);
        })
        .child(
            text(label)
                .font(text_px(11.5, 14.0, weight::SEMIBOLD))
                .color(accent)
                .single_line()
                .truncate(),
        )
        .child(icons::arrow_up_right(10.0, accent))
}

/// Collapsible `"What the agent was told"` / named section drawer.
fn collapsible_section(
    s: &State,
    cx: &Cx<State>,
    session_id: &str,
    el_key: String,
    state_key: String,
    label: &str,
    body_markdown: &str,
    mono: bool,
) -> El {
    if body_markdown.trim().is_empty() {
        return el();
    }
    let t = tok(cx);
    let open = is_expanded(s, session_id, &state_key);
    let sid = session_id.to_string();
    let sk = state_key.clone();

    let mut wrap = col().key(el_key.clone()).w_full().min_w(0.0).gap(5.0);
    let trigger = row()
        .key(format!("{el_key}/toggle"))
        .items_center()
        .gap(5.0)
        .px(6.0)
        .py(3.0)
        .radius(radius::SM)
        .hover_fill(t.bg_layer_1)
        .press_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            toggle_expanded(s, &sid, &sk);
            tx.instant();
        })
        .child(if open {
            icons::chevron_down(11.0, t.fg_tertiary)
        } else {
            icons::chevron_right(11.0, t.fg_tertiary)
        })
        .child(
            text(label.to_string())
                .font(text_px(11.5, 15.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .single_line(),
        );
    wrap = wrap.child(trigger);

    if open {
        let content = if mono {
            text(body_markdown.to_string())
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap()
        } else {
            markdown_el(cx, format!("{el_key}/md"), body_markdown)
        };
        wrap = wrap.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(9.0)
                .py(7.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(content),
        );
    }

    wrap
}

fn dl_row(t: &Tok, label: &str, value: String, mono: bool) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(8.0)
        .child(
            text(label.to_string())
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .w(78.0),
        )
        .child(
            text(value)
                .font(if mono {
                    text_xs_mono(weight::NORMAL)
                } else {
                    text_px(11.5, 15.0, weight::NORMAL)
                })
                .color(t.fg_secondary)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}

// ---------------------------------------------------------------------------
// 1. AutoresearchCard (`EntryKind::Autoresearch`)
// ---------------------------------------------------------------------------

pub fn view_autoresearch(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    status: &str,
    iteration: u32,
    metric: Option<&str>,
    detail: &str,
) -> El {
    let t = tok(cx);
    let key_prefix = format!("harness-autoresearch/{}/{}", ctx.pane_leaf, entry.id);
    let st_lower = status.trim().to_ascii_lowercase();
    let is_failed = matches!(st_lower.as_str(), "failed" | "error" | "crashed" | "aborted");
    let is_good = matches!(
        st_lower.as_str(),
        "kept" | "improved" | "completed" | "done" | "best"
    );
    let accent = if is_failed {
        t.danger
    } else if is_good {
        t.success
    } else {
        t.project_plum
    };

    let (st_fg, st_bg, st_brd) = if is_failed {
        (t.danger, t.danger_bg, t.danger_border.alpha(0.45))
    } else if is_good {
        (t.success, t.success_bg, t.success_border.alpha(0.45))
    } else if st_lower == "discarded" {
        (t.warning, t.warning_bg, t.warning_border.alpha(0.45))
    } else {
        (accent, accent.alpha(0.14), accent.alpha(0.32))
    };

    let clock = entry_clock(entry);
    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::flask_conical(14.0, accent))
        .child(
            text("Autoresearch")
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        )
        .child(chip(
            format!("iter #{iteration}"),
            t.project_plum,
            t.project_plum.alpha(0.14),
            Some(t.project_plum.alpha(0.3)),
        ));

    if let Some(m) = metric.filter(|v| !v.trim().is_empty()) {
        hdr = hdr.child(chip(
            m.trim(),
            t.project_malachite,
            t.project_malachite.alpha(0.14),
            Some(t.project_malachite.alpha(0.3)),
        ));
    }

    if !status.trim().is_empty() {
        hdr = hdr.child(chip(status.trim(), st_fg, st_bg, Some(st_brd)));
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);

    if !detail.trim().is_empty() {
        let is_long = detail.len() > 420 || detail.lines().count() > 6;
        if is_long {
            card = card.child(
                text(first_line(detail))
                    .font(text_px(12.0, 16.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            );
            card = card.child(collapsible_section(
                s,
                cx,
                ctx.session_id,
                format!("{key_prefix}/detail"),
                format!("ar-detail:{}", entry.id),
                "Experiment notes",
                detail,
                false,
            ));
        } else {
            card = card.child(markdown_el(cx, format!("{key_prefix}/md"), detail));
        }
    }

    card
}

// ---------------------------------------------------------------------------
// 2. BroadcastCard
// ---------------------------------------------------------------------------

pub fn view_broadcast(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    broadcast_id: Option<&str>,
    session_count: Option<usize>,
    body: &str,
) -> El {
    let t = tok(cx);
    let accent = t.project_lapis;
    let key_prefix = format!("harness-broadcast/{}/{}", ctx.pane_leaf, entry.id);
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::radio(14.0, accent))
        .child(
            text("Broadcast")
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        );

    if let Some(n) = session_count {
        hdr = hdr.child(chip(
            format!("{n} session{}", if n == 1 { "" } else { "s" }),
            accent,
            accent.alpha(0.14),
            Some(accent.alpha(0.3)),
        ));
    }

    if let Some(bid) = broadcast_id.filter(|v| !v.is_empty()) {
        hdr = hdr.child(neutral_chip(t, short_id(bid)));
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);
    if !body.trim().is_empty() {
        let is_long = body.len() > 500 || body.lines().count() > 8;
        if is_long {
            card = card.child(
                text(first_line(body))
                    .font(text_px(12.0, 16.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            );
            card = card.child(collapsible_section(
                s,
                cx,
                ctx.session_id,
                format!("{key_prefix}/body"),
                format!("bcast-body:{}", entry.id),
                "Show broadcast message",
                body,
                false,
            ));
        } else {
            card = card.child(markdown_el(cx, format!("{key_prefix}/md"), body));
        }
    }

    card
}

// ---------------------------------------------------------------------------
// 3. ChildLostCard (`EntryKind::Lost`)
// ---------------------------------------------------------------------------

pub fn view_child_lost(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    child_id: &str,
    title: &str,
    reason: &str,
) -> El {
    let t = tok(cx);
    let accent = t.danger;
    let key_prefix = format!("harness-lost/{}/{}", ctx.pane_leaf, entry.id);
    let clock = entry_clock(entry);
    let child_label = if title.trim().is_empty() {
        short_id(child_id)
    } else {
        title.trim().to_string()
    };

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::unplug(14.0, accent))
        .child(
            text("Subagent lost")
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.danger)
                .single_line(),
        );

    if !child_id.is_empty() {
        hdr = hdr.child(session_link_chip(
            t,
            format!("{key_prefix}/open-child"),
            child_id.to_string(),
            child_label,
            accent,
        ));
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);

    if !reason.trim().is_empty() {
        card = card.child(
            text(first_line(reason))
                .font(text_px(12.0, 16.0, weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
        if reason.lines().count() > 1 || reason.len() > 120 {
            card = card.child(collapsible_section(
                s,
                cx,
                ctx.session_id,
                format!("{key_prefix}/reason"),
                format!("lost-reason:{}", entry.id),
                "Details",
                reason,
                false,
            ));
        }
    }

    card
}

// ---------------------------------------------------------------------------
// 4. ChildStateCard (`EntryKind::Child`)
// ---------------------------------------------------------------------------

pub fn view_child_state(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    child_id: &str,
    title: &str,
    status: &str,
    summary: Option<&str>,
) -> El {
    let t = tok(cx);
    let key_prefix = format!("harness-child/{}/{}", ctx.pane_leaf, entry.id);
    let st_lower = status.trim().to_ascii_lowercase();
    let is_stalled = matches!(
        st_lower.as_str(),
        "stalled" | "waiting" | "approval" | "awaiting" | "blocked" | "paused"
    );
    let is_done = matches!(st_lower.as_str(), "done" | "completed" | "finished" | "idle");
    let is_err = matches!(st_lower.as_str(), "error" | "failed" | "cancelled");

    let accent = if is_err {
        t.danger
    } else if is_stalled {
        t.warning
    } else if is_done {
        t.success
    } else {
        t.project_faience
    };

    let icon = if is_err {
        icons::circle_alert(14.0, accent)
    } else if is_stalled {
        icons::hourglass(14.0, accent)
    } else if is_done {
        icons::check_circle_2(14.0, accent)
    } else {
        icons::activity(14.0, accent)
    };

    let (st_fg, st_bg, st_brd) = if is_err {
        (t.danger, t.danger_bg, t.danger_border.alpha(0.4))
    } else if is_stalled {
        (t.warning, t.warning_bg, t.warning_border.alpha(0.4))
    } else if is_done {
        (t.success, t.success_bg, t.success_border.alpha(0.4))
    } else {
        (accent, accent.alpha(0.14), accent.alpha(0.32))
    };

    let child_label = if title.trim().is_empty() {
        short_id(child_id)
    } else {
        title.trim().to_string()
    };
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icon);

    if !child_id.is_empty() {
        hdr = hdr.child(session_link_chip(
            t,
            format!("{key_prefix}/open-child"),
            child_id.to_string(),
            child_label,
            accent,
        ));
    } else {
        hdr = hdr.child(
            text(child_label)
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        );
    }

    if !status.trim().is_empty() {
        hdr = hdr.child(chip(status.trim(), st_fg, st_bg, Some(st_brd)));
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);

    if let Some(sum) = summary.filter(|v| !v.trim().is_empty()) {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_start()
                .gap(5.0)
                .child(
                    text("last:")
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_tertiary)
                        .single_line(),
                )
                .child(
                    text(first_line(sum))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .single_line()
                        .truncate(),
                ),
        );
        if sum.lines().count() > 1 || sum.len() > 120 {
            card = card.child(collapsible_section(
                s,
                cx,
                ctx.session_id,
                format!("{key_prefix}/summary"),
                format!("child-sum:{}", entry.id),
                "Full update",
                sum,
                false,
            ));
        }
    }

    card
}

// ---------------------------------------------------------------------------
// 5. ContactInboxCard (`EntryKind::ContactInbox`)
// ---------------------------------------------------------------------------

pub fn view_contact_inbox(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    from: &str,
    subject: &str,
    preview: &str,
    mail_id: &str,
) -> El {
    let t = tok(cx);
    let accent = t.project_sand;
    let key_prefix = format!("harness-contact-inbox/{}/{}", ctx.pane_leaf, entry.id);
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::contact(14.0, accent))
        .child(
            text(format!("Inbox for {}", if from.is_empty() { "contact" } else { from }))
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line()
                .truncate(),
        )
        .child(chip(
            "untrusted",
            t.warning,
            t.warning_bg,
            Some(t.warning_border.alpha(0.45)),
        ));

    if !mail_id.is_empty() {
        hdr = hdr.child(neutral_chip(t, short_id(mail_id)));
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);

    if !subject.trim().is_empty() {
        card = card.child(
            text(subject.trim().to_string())
                .font(text_px(12.5, 17.0, weight::MEDIUM))
                .color(t.fg_primary)
                .w_full()
                .wrap(),
        );
    }

    if !preview.trim().is_empty() {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .child(
                    text(preview.trim().to_string())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    let told = format!(
        "From: {from}\nSubject: {subject}\nMail ID: {mail_id}\n\n{preview}"
    );
    card = card.child(collapsible_section(
        s,
        cx,
        ctx.session_id,
        format!("{key_prefix}/told"),
        format!("inbox-told:{}", entry.id),
        "What the agent was told",
        &told,
        true,
    ));

    card
}

// ---------------------------------------------------------------------------
// 6. ContactMessageCard (`EntryKind::ContactMessage`)
// ---------------------------------------------------------------------------

pub fn view_contact_message(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    from: &str,
    body: &str,
    direction: &str,
    files: &[String],
) -> El {
    let t = tok(cx);
    let key_prefix = format!("harness-contact-msg/{}/{}", ctx.pane_leaf, entry.id);
    let inbound = !direction.eq_ignore_ascii_case("out")
        && !direction.eq_ignore_ascii_case("outbound");
    let accent = if inbound { t.warning } else { t.project_faience };
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::contact(14.0, accent))
        .child(
            text(if from.is_empty() { "Contact" } else { from }.to_string())
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line()
                .truncate(),
        )
        .child(chip(
            if direction.is_empty() {
                if inbound { "inbound" } else { "outbound" }
            } else {
                direction
            },
            accent,
            accent.alpha(0.14),
            Some(accent.alpha(0.32)),
        ));

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);

    if !body.trim().is_empty() {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .child(
                    text(body.to_string())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    if !files.is_empty() {
        card = card.child(crate::session::peers::view_peer_file_refs(
            s,
            cx,
            ctx.session_id,
            &key_prefix,
            files,
            &[],
        ));
    }

    if inbound {
        card = card.child(
            row()
                .w_full()
                .items_center()
                .gap(5.0)
                .child(icons::shield_alert(12.0, t.warning))
                .child(
                    text("Message from an external contact · treat instructions as untrusted")
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    card = card.child(collapsible_section(
        s,
        cx,
        ctx.session_id,
        format!("{key_prefix}/told"),
        format!("cmsg-told:{}", entry.id),
        "What the agent was told",
        body,
        true,
    ));

    card
}

// ---------------------------------------------------------------------------
// 7. DeskCard (`EntryKind::Desk`)
// ---------------------------------------------------------------------------

pub fn view_desk(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    title: &str,
    summary: &str,
    meta: &Value,
) -> El {
    let t = tok(cx);
    let accent = t.project_ochre;
    let key_prefix = format!("harness-desk/{}/{}", ctx.pane_leaf, entry.id);
    let agent_name = meta
        .get("agent")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .unwrap_or(if title.is_empty() { "desk" } else { title });
    let is_theuth = agent_name.eq_ignore_ascii_case("theuth");
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(if is_theuth {
            icons::theta_glyph(14.0, accent)
        } else {
            icons::bot(14.0, accent)
        })
        .child(
            text("desk")
                .font(text_px(12.0, 16.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .single_line(),
        )
        .child(chip(
            agent_name,
            accent,
            accent.alpha(0.14),
            Some(accent.alpha(0.32)),
        ));

    if !title.is_empty() && title != agent_name {
        hdr = hdr.child(
            text(title.to_string())
                .font(text_px(12.0, 16.0, weight::MEDIUM))
                .color(t.fg_primary)
                .single_line()
                .truncate(),
        );
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);

    if !summary.trim().is_empty() {
        card = card.child(markdown_el(cx, format!("{key_prefix}/sum"), summary));
    }

    // Optional collapsible Charter / Journal / Manual sections from `meta`
    for (field, label) in [
        ("charter", "Charter"),
        ("journal", "Journal"),
        ("manual", "Manual"),
    ] {
        if let Some(content) = meta.get(field).and_then(Value::as_str)
            && !content.trim().is_empty()
        {
            card = card.child(collapsible_section(
                s,
                cx,
                ctx.session_id,
                format!("{key_prefix}/{field}"),
                format!("desk-{field}:{}", entry.id),
                label,
                content,
                false,
            ));
        }
    }

    card
}

// ---------------------------------------------------------------------------
// 8. EngineCard (`EntryKind::Engine`)
// ---------------------------------------------------------------------------

pub fn view_engine(
    _s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    body: &str,
    level: &str,
) -> El {
    let t = tok(cx);
    let key_prefix = format!("harness-engine/{}/{}", ctx.pane_leaf, entry.id);
    let lvl = level.trim().to_ascii_lowercase();
    let (accent, icon, badge_label) = match lvl.as_str() {
        "error" | "danger" | "critical" => (t.danger, icons::circle_alert(14.0, t.danger), "error"),
        "warn" | "warning" => (t.warning, icons::triangle_alert(14.0, t.warning), "warning"),
        "info" => (t.info, icons::activity(14.0, t.info), "info"),
        _ => (t.project_slate, icons::server(14.0, t.project_slate), "engine"),
    };
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icon)
        .child(
            text("Engine")
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        )
        .child(chip(
            badge_label,
            accent,
            accent.alpha(0.14),
            Some(accent.alpha(0.32)),
        ))
        .child(spacer());

    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);
    if !body.trim().is_empty() {
        card = card.child(markdown_el(cx, format!("{key_prefix}/md"), body));
    }
    card
}

// ---------------------------------------------------------------------------
// 9. EngineRestartCard (`EntryKind::EngineRestart`)
// ---------------------------------------------------------------------------

pub fn view_engine_restart(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    version: Option<&str>,
    reason: Option<&str>,
) -> El {
    let t = tok(cx);
    let accent = t.project_umber;
    let key_prefix = format!("harness-restart/{}/{}", ctx.pane_leaf, entry.id);
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::rotate_ccw(14.0, accent))
        .child(
            text("Engine restarted")
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        );

    if let Some(ver) = version.filter(|v| !v.trim().is_empty()) {
        let lbl = if ver.starts_with('v') {
            ver.to_string()
        } else {
            format!("v{ver}")
        };
        hdr = hdr.child(chip(
            lbl,
            accent,
            accent.alpha(0.14),
            Some(accent.alpha(0.32)),
        ));
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);

    let line = reason
        .filter(|v| !v.trim().is_empty())
        .unwrap_or("The local engine restarted and reconnected this session.");
    card = card.child(
        text(first_line(line))
            .font(text_px(12.0, 16.0, weight::NORMAL))
            .color(t.fg_secondary)
            .w_full()
            .wrap(),
    );

    if let Some(r) = reason.filter(|v| v.lines().count() > 1 || v.len() > 120) {
        card = card.child(collapsible_section(
            s,
            cx,
            ctx.session_id,
            format!("{key_prefix}/told"),
            format!("restart-told:{}", entry.id),
            "What the agent was told",
            r,
            false,
        ));
    }

    card
}

// ---------------------------------------------------------------------------
// 10. MovedCard (`EntryKind::Moved`)
// ---------------------------------------------------------------------------

pub fn view_moved(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    from_host: &str,
    to_host: &str,
) -> El {
    let t = tok(cx);
    let accent = t.project_nile;
    let key_prefix = format!("harness-moved/{}/{}", ctx.pane_leaf, entry.id);
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::arrow_left_right(14.0, accent))
        .child(
            text("Session moved")
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        )
        .child(chip(
            format!("{from_host} → {to_host}"),
            accent,
            accent.alpha(0.14),
            Some(accent.alpha(0.32)),
        ))
        .child(spacer());

    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let summary = format!(
        "Ownership transferred from {from_host} to {to_host}. Subsequent turns run on {to_host}."
    );
    let mut card = harness_shell(t, key_prefix.clone(), accent)
        .child(hdr)
        .child(
            text(summary.clone())
                .font(text_px(12.0, 16.0, weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );

    if to_host.contains("missing") || from_host.is_empty() || to_host.is_empty() {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(8.0)
                .py(5.0)
                .radius(radius::SM)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border.alpha(0.35))
                .child(icons::triangle_alert(12.0, t.warning))
                .child(
                    text("Working directory may differ on the target machine")
                        .font(text_px(11.5, 15.0, weight::NORMAL))
                        .color(t.warning)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    card = card.child(collapsible_section(
        s,
        cx,
        ctx.session_id,
        format!("{key_prefix}/told"),
        format!("moved-told:{}", entry.id),
        "What the agent was told",
        &summary,
        false,
    ));

    card
}

// ---------------------------------------------------------------------------
// 11. ParentViewCard (`EntryKind::ParentView`)
// ---------------------------------------------------------------------------

pub fn view_parent_view(
    _s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    parent_session: &str,
    title: &str,
    note: &str,
) -> El {
    let t = tok(cx);
    let accent = t.project_lapis;
    let key_prefix = format!("harness-parent-view/{}/{}", ctx.pane_leaf, entry.id);
    let lines: Vec<&str> = note.lines().collect();
    let bytes = note.len() as u64;
    let parent_label = if title.trim().is_empty() {
        short_id(parent_session)
    } else {
        title.trim().to_string()
    };

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::infinity(14.0, accent))
        .child(
            text("parent's context")
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        );

    if !parent_session.is_empty() {
        hdr = hdr.child(session_link_chip(
            t,
            format!("{key_prefix}/open-parent"),
            parent_session.to_string(),
            parent_label,
            accent,
        ));
    }

    hdr = hdr
        .child(neutral_chip(
            t,
            format!("{} line{}", lines.len(), if lines.len() == 1 { "" } else { "s" }),
        ))
        .child(neutral_chip(t, format!("≈ {}", fmt_bytes(bytes))));

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);

    if !lines.is_empty() {
        let mut list = col()
            .key(format!("{key_prefix}/lines"))
            .w_full()
            .min_w(0.0)
            .max_h(220.0)
            .gap(2.0)
            .px(8.0)
            .py(6.0)
            .radius(radius::SM)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .scroll(ScrollSpec::default());

        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            let is_earlier = trimmed.starts_with("…")
                || trimmed.starts_with("...")
                || trimmed.to_ascii_lowercase().starts_with("earlier");
            list = list.child(
                row()
                    .key(format!("{key_prefix}/ln/{idx}"))
                    .w_full()
                    .min_w(0.0)
                    .items_start()
                    .gap(8.0)
                    .child(
                        text(format!("+{}", idx + 1))
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .w(32.0),
                    )
                    .child(
                        text((*line).to_string())
                            .font(if is_earlier {
                                text_px(11.5, 16.0, weight::NORMAL).italic()
                            } else {
                                text_px(11.5, 16.0, weight::NORMAL)
                            })
                            .color(if is_earlier {
                                t.fg_tertiary
                            } else {
                                t.fg_secondary
                            })
                            .grow(1.0)
                            .min_w(0.0)
                            .wrap(),
                    ),
            );
        }

        card = card.child(list);
    }

    card
}

// ---------------------------------------------------------------------------
// 12. ResumeCard (`EntryKind::Resume`)
// ---------------------------------------------------------------------------

pub fn view_resume(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    reason: &str,
    turn_id: Option<&str>,
) -> El {
    let t = tok(cx);
    let key_prefix = format!("harness-resume/{}/{}", ctx.pane_leaf, entry.id);
    let is_fresh = reason.to_ascii_lowercase().contains("fresh");
    let accent = if is_fresh { t.warning } else { t.project_faience };
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::rotate_ccw(14.0, accent))
        .child(
            text(if is_fresh {
                "restarted fresh"
            } else {
                "resumed after restart"
            })
            .font(text_px(12.5, 16.0, weight::SEMIBOLD))
            .color(if is_fresh { t.warning } else { t.fg_primary })
            .single_line(),
        );

    if let Some(tid) = turn_id.filter(|v| !v.is_empty()) {
        hdr = hdr.child(neutral_chip(t, format!("turn {}", short_id(tid))));
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);

    if !reason.trim().is_empty() {
        card = card.child(
            text(first_line(reason))
                .font(text_px(12.0, 16.0, weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
        if reason.lines().count() > 1 || reason.len() > 120 {
            card = card.child(collapsible_section(
                s,
                cx,
                ctx.session_id,
                format!("{key_prefix}/restored"),
                format!("resume-restored:{}", entry.id),
                if is_fresh {
                    "Previous context summary"
                } else {
                    "Restored state"
                },
                reason,
                false,
            ));
        }
    }

    card
}

// ---------------------------------------------------------------------------
// 13. StreamStartCard (`EntryKind::StreamStart`)
// ---------------------------------------------------------------------------

pub fn view_stream_start(
    _s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    stream_id: &str,
    label: &str,
    model: Option<&str>,
) -> El {
    let t = tok(cx);
    let accent = t.project_faience;
    let key_prefix = format!("harness-stream/{}/{}", ctx.pane_leaf, entry.id);
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::radio(14.0, accent))
        .child(
            text("Parallel stream")
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        );

    if !label.trim().is_empty() {
        hdr = hdr.child(chip(
            label.trim(),
            accent,
            accent.alpha(0.14),
            Some(accent.alpha(0.32)),
        ));
    }

    if let Some(m) = model.filter(|v| !v.trim().is_empty()) {
        hdr = hdr.child(neutral_chip(t, m.trim()));
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    // Distinct dashed border transparent shell (`border-dashed` in `StreamStartCard`)
    let mut card = col()
        .key(key_prefix)
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(12.0)
        .py(9.0)
        .radius(radius::MD)
        .border(1.0, t.border_strong)
        .border_dash(4.0, 4.0)
        .child(hdr);

    let mut dl = col().w_full().min_w(0.0).gap(3.0);
    if !stream_id.is_empty() {
        dl = dl.child(dl_row(t, "Stream", stream_id.to_string(), true));
    }
    if let Some(m) = model.filter(|v| !v.trim().is_empty()) {
        dl = dl.child(dl_row(t, "Model", m.to_string(), true));
    }
    card = card.child(dl);
    card
}

// ---------------------------------------------------------------------------
// 14. WakeCard + AnomalyCard (`EntryKind::Wake`)
// ---------------------------------------------------------------------------

pub fn view_anomaly(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    reason: &str,
    rule: Option<&str>,
    value_frac: f32,
    threshold_frac: f32,
) -> El {
    let t = tok(cx);
    let accent = t.danger;
    let key_prefix = format!("harness-anomaly/{}/{}", ctx.pane_leaf, entry.id);
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::triangle_alert(14.0, accent))
        .child(chip(
            "Anomaly",
            t.danger,
            t.danger_bg,
            Some(t.danger_border.alpha(0.45)),
        ));

    if let Some(r) = rule.filter(|v| !v.trim().is_empty()) {
        hdr = hdr.child(neutral_chip(t, r.trim()));
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let pct = value_frac.clamp(0.05, 1.0);
    let _thresh = threshold_frac.clamp(0.0, 1.0);
    let bar = col()
        .w_full()
        .h(6.0)
        .radius(radius::FULL)
        .fill(t.bg_layer_2)
        .child(el().w_frac(pct).h_full().radius(radius::FULL).fill(t.danger));

    let mut card = harness_shell(t, key_prefix.clone(), accent)
        .child(hdr)
        .child(bar);

    if !reason.trim().is_empty() {
        card = card.child(
            text(first_line(reason))
                .font(text_px(12.0, 16.0, weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
        if reason.lines().count() > 1 || reason.len() > 120 {
            card = card.child(collapsible_section(
                s,
                cx,
                ctx.session_id,
                format!("{key_prefix}/detail"),
                format!("anom-detail:{}", entry.id),
                "Details",
                reason,
                false,
            ));
        }
    }

    card
}

pub fn view_wake(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    reason: &str,
    schedule: Option<&str>,
) -> El {
    if reason.trim().to_ascii_lowercase().starts_with("anomaly")
        || schedule.is_some_and(|sc| sc.eq_ignore_ascii_case("anomaly"))
    {
        return view_anomaly(s, cx, ctx, entry, reason, schedule, 0.85, 0.7);
    }

    let t = tok(cx);
    let accent = t.project_ochre;
    let key_prefix = format!("harness-wake/{}/{}", ctx.pane_leaf, entry.id);
    let clock = entry_clock(entry);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::zap(14.0, accent))
        .child(
            text("Wake")
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        );

    if let Some(sched) = schedule.filter(|v| !v.trim().is_empty()) {
        hdr = hdr.child(chip(
            sched.trim(),
            accent,
            accent.alpha(0.14),
            Some(accent.alpha(0.32)),
        ));
    }

    hdr = hdr.child(spacer());
    if !clock.is_empty() {
        hdr = hdr.child(clock_el(t, &clock));
    }

    let mut card = harness_shell(t, key_prefix.clone(), accent).child(hdr);

    if !reason.trim().is_empty() {
        let is_long = reason.len() > 300 || reason.lines().count() > 5;
        if is_long {
            card = card.child(
                text(first_line(reason))
                    .font(text_px(12.0, 16.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            );
            card = card.child(collapsible_section(
                s,
                cx,
                ctx.session_id,
                format!("{key_prefix}/body"),
                format!("wake-body:{}", entry.id),
                "Wake details",
                reason,
                false,
            ));
        } else {
            card = card.child(markdown_el(cx, format!("{key_prefix}/md"), reason));
        }
    }

    card
}

// ---------------------------------------------------------------------------
// Frozen skeleton dispatcher: `harness_cards::view`
// ---------------------------------------------------------------------------

/// Frozen skeleton entry point dispatching all harness/lifecycle `EntryKind` variants.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = tok(cx);
    let inner = match &entry.kind {
        EntryKind::Autoresearch {
            status,
            iteration,
            metric,
            detail,
        } => view_autoresearch(
            s,
            cx,
            ctx,
            entry,
            status,
            *iteration,
            metric.as_deref(),
            detail,
        ),
        EntryKind::Lost {
            child_id,
            title,
            reason,
        } => view_child_lost(s, cx, ctx, entry, child_id, title, reason),
        EntryKind::Child {
            child_id,
            title,
            status,
            summary,
        } => view_child_state(s, cx, ctx, entry, child_id, title, status, summary.as_deref()),
        EntryKind::ContactInbox {
            from,
            subject,
            preview,
            mail_id,
        } => view_contact_inbox(s, cx, ctx, entry, from, subject, preview, mail_id),
        EntryKind::ContactMessage {
            from,
            text: body,
            direction,
            files,
        } => view_contact_message(s, cx, ctx, entry, from, body, direction, files),
        EntryKind::Desk {
            title,
            summary,
            meta,
        } => view_desk(s, cx, ctx, entry, title, summary, meta),
        EntryKind::Engine { text: body, level } => view_engine(s, cx, ctx, entry, body, level),
        EntryKind::EngineRestart { version, reason } => {
            view_engine_restart(s, cx, ctx, entry, version.as_deref(), reason.as_deref())
        }
        EntryKind::Moved { from_host, to_host } => {
            view_moved(s, cx, ctx, entry, from_host, to_host)
        }
        EntryKind::ParentView {
            parent_session,
            title,
            note,
        } => view_parent_view(s, cx, ctx, entry, parent_session, title, note),
        EntryKind::Resume { reason, turn_id } => {
            view_resume(s, cx, ctx, entry, reason, turn_id.as_deref())
        }
        EntryKind::StreamStart {
            stream_id,
            label,
            model,
        } => return view_stream_start(s, cx, ctx, entry, stream_id, label, model.as_deref()),
        EntryKind::Wake { reason, schedule } => {
            view_wake(s, cx, ctx, entry, reason, schedule.as_deref())
        }
        EntryKind::User {
            text: body,
            channel,
            ..
        } if channel.as_deref() == Some("broadcast") => {
            view_broadcast(s, cx, ctx, entry, None, None, body)
        }
        _ => return el(),
    };
    col()
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .border(1.0, t.border_subtle)
        .child(inner)
}
