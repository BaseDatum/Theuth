//! Simple entry renderers: `MessageCompacted`, `MessageInfo`, `MessageVision`, `Interrupted`,
//! `AdvisorNoteCard`, `StreamNoteRow`, `StreamDone`, plus `MeetingCard` and `LongText`.
//!
//! Lane: `session-transcript-messages`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/MessageCompacted.tsx`
//! - `crates/desktop/ui/src/components/chat/MessageInfo.tsx`
//! - `crates/desktop/ui/src/components/chat/MessageVision.tsx`
//! - `crates/desktop/ui/src/components/chat/AdvisorNoteCard.tsx`
//! - `crates/desktop/ui/src/components/chat/StreamNoteRow.tsx`
//! - `crates/desktop/ui/src/components/chat/MeetingCard.tsx`
//! - `crates/desktop/ui/src/components/chat/LongText.tsx`

#![allow(dead_code, unused_variables)]

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, spacer, text};
use rune_kit::Markdown;

use crate::app::State;
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind, chrome, citations};
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit::kit;

// ---------------------------------------------------------------------------
// Frozen seam: `view`
// ---------------------------------------------------------------------------

/// Dispatches simple transcript entries (`Compacted`, `Info`, `Vision`, `Interrupted`,
/// `Advisory`, `SiblingNote`, `StreamDone`).
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    match &entry.kind {
        EntryKind::Compacted {
            before_tokens,
            after_tokens,
            summary,
        } => view_compacted(
            s,
            cx,
            ctx,
            entry,
            *before_tokens,
            *after_tokens,
            summary.as_deref(),
        ),
        EntryKind::Info { text: body, subtle } => view_info(s, cx, ctx, entry, body, *subtle),
        EntryKind::Vision {
            caption,
            image_path,
            mime,
        } => view_vision(
            s,
            cx,
            ctx,
            entry,
            caption,
            image_path.as_deref(),
            mime.as_deref(),
        ),
        EntryKind::Interrupted { reason } => view_interrupted(cx, ctx, entry, reason.as_deref()),
        EntryKind::Advisory {
            text: body,
            model,
            kind,
        } => view_advisory(s, cx, ctx, entry, body, model.as_deref(), kind),
        EntryKind::SiblingNote {
            from_stream,
            text: body,
        } => view_sibling_note(s, cx, ctx, entry, from_stream, body),
        EntryKind::StreamDone { stream_id, summary } => {
            view_stream_done(s, cx, ctx, entry, stream_id, summary.as_deref())
        }
        _ => el().key(format!(
            "session/{}/simple-other/{}",
            ctx.session_id, entry.id
        )),
    }
}

// ---------------------------------------------------------------------------
// `MessageCompacted` (`MessageCompacted.tsx`)
// ---------------------------------------------------------------------------

fn view_compacted(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    before_tokens: u64,
    after_tokens: u64,
    summary: Option<&str>,
) -> El {
    let t = tok(cx);
    let disc_key = format!("compacted/{}", entry.id);
    let open = chrome::is_expanded(s, ctx.session_id, &disc_key);
    let has_summary = summary.is_some_and(|m| !m.trim().is_empty());

    let token_span = if before_tokens > 0 || after_tokens > 0 {
        format!(
            " · {} → {} tokens",
            chrome::format_tokens(before_tokens),
            chrome::format_tokens(after_tokens)
        )
    } else {
        String::new()
    };
    let pill_label = format!("Context compacted{token_span}");

    let sid = ctx.session_id.to_string();
    let k_toggle = disc_key.clone();

    let mut pill = row()
        .key(format!("session/{}/compacted-btn/{}", ctx.session_id, entry.id))
        .items_center()
        .gap(6.0)
        .px(10.0)
        .py(3.0)
        .radius(radius::FULL)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(icons::layers(11.0, t.fg_tertiary))
        .child(
            text(pill_label.clone())
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        );

    if has_summary {
        pill = pill
            .role("button")
            .label(format!("{pill_label} (toggle summary)"))
            .hover_fill(t.bg_layer_2)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .child(if open {
                icons::chevron_down(11.0, t.fg_tertiary)
            } else {
                icons::chevron_right(11.0, t.fg_tertiary)
            })
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                chrome::toggle_key(st, &sid, &k_toggle);
            });
    }

    let divider = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(10.0)
        .py(6.0)
        .child(el().h(1.0).grow(1.0).fill(t.border_subtle))
        .child(pill)
        .child(el().h(1.0).grow(1.0).fill(t.border_subtle));

    let mut root = col()
        .key(format!("session/{}/compacted/{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(divider);

    if open
        && let Some(md) = summary.filter(|m| !m.trim().is_empty())
    {
        let search_query = s
            .session
            .slices
            .get(ctx.session_id)
            .filter(|sl| sl.search_open && !sl.search_query.trim().is_empty())
            .map(|sl| sl.search_query.as_str());
        let memo_id = format!(
            "session/{}/{}/compacted-md-wrap/{}",
            ctx.session_id, ctx.pane_leaf, entry.id
        );
        let version = (
            ctx.session_id,
            entry.id.as_str(),
            md.len(),
            citations::key_hash(md),
            search_query,
            cx.system_dark(),
        );
        let summary_box = rune::memo(memo_id, version, || {
            let rendered = Markdown::new(md)
                .key(format!(
                    "session/{}/compacted-md/{}",
                    ctx.session_id, entry.id
                ))
                .selectable(true)
                .scroll_wide(true)
                .wrap_anywhere(true)
                .on_link_key("theuth-href")
                .on_link_tx::<State>(|st, href, tx| {
                    citations::open_theuth_href(st, href, tx);
                })
                .build(&kit(cx));

            col()
                .w_full()
                .min_w(0.0)
                .padding(12.0)
                .radius(radius::MD)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(rendered)
        });

        root = root.child(summary_box);
    }

    root
}

// ---------------------------------------------------------------------------
// `MessageInfo` (`MessageInfo.tsx`)
// ---------------------------------------------------------------------------

fn view_info(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    body: &str,
    subtle: bool,
) -> El {
    let t = tok(cx);
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return el().key(format!("session/{}/info-empty/{}", ctx.session_id, entry.id));
    }

    if subtle {
        return row()
            .key(format!("session/{}/info/{}", ctx.session_id, entry.id))
            .w_full()
            .min_w(0.0)
            .justify_center()
            .py(4.0)
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(3.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_1.alpha(0.75))
                    .border(1.0, t.border_subtle)
                    .child(icons::info(11.0, t.fg_tertiary))
                    .child(
                        text(trimmed)
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.fg_tertiary)
                            .wrap()
                            .selectable(true),
                    ),
            );
    }

    let is_long = trimmed.len() > 260 || trimmed.lines().count() > 4;
    let disc_key = format!("info/{}", entry.id);
    let open = !is_long || chrome::is_expanded(s, ctx.session_id, &disc_key);
    let sid = ctx.session_id.to_string();
    let k_toggle = disc_key.clone();

    let mut card = col()
        .key(format!("session/{}/info/{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .gap(6.0)
        .radius(radius::MD)
        .fill(t.status_info_bg)
        .border(1.0, t.status_info_border.alpha(0.35));

    if is_long {
        let first_line = trimmed.lines().next().unwrap_or(trimmed);
        card = card.child(
            row()
                .key(format!("session/{}/info-hdr/{}", ctx.session_id, entry.id))
                .role("button")
                .label("Toggle notice details")
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(icons::info(13.0, t.status_info_fg))
                .child(
                    text(first_line)
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate()
                        .min_w(0.0)
                        .grow(1.0),
                )
                .child(if open {
                    icons::chevron_down(12.0, t.fg_tertiary)
                } else {
                    icons::chevron_right(12.0, t.fg_tertiary)
                })
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    chrome::toggle_key(st, &sid, &k_toggle);
                }),
        );
        if open {
            card = card.child(
                text(trimmed)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap()
                    .wrap_anywhere()
                    .selectable(true),
            );
        }
    } else {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(icons::info(13.0, t.status_info_fg))
                .child(
                    text(trimmed)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap()
                        .wrap_anywhere()
                        .selectable(true)
                        .min_w(0.0)
                        .grow(1.0),
                ),
        );
    }

    card
}

// ---------------------------------------------------------------------------
// `MessageVision` (`MessageVision.tsx`)
// ---------------------------------------------------------------------------

fn view_vision(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    caption: &str,
    image_path: Option<&str>,
    mime: Option<&str>,
) -> El {
    let t = tok(cx);
    let disc_key = format!("vision/{}", entry.id);
    let open = chrome::is_expanded(s, ctx.session_id, &disc_key);
    let sid = ctx.session_id.to_string();
    let k_toggle = disc_key.clone();
    let summary_text = if caption.trim().is_empty() {
        "Visual context captured"
    } else {
        caption.trim()
    };

    let mut header = row()
        .key(format!("session/{}/vision-hdr/{}", ctx.session_id, entry.id))
        .role("button")
        .label("Toggle vision context")
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .child(icons::eye(14.0, t.status_info_fg))
        .child(
            text(summary_text)
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate()
                .min_w(0.0)
                .grow(1.0),
        );

    if let Some(m) = mime.filter(|m| !m.trim().is_empty()) {
        header = header.child(
            el()
                .px(6.0)
                .py(1.0)
                .radius(radius::SM)
                .fill(t.bg_layer_2.alpha(0.7))
                .child(
                    text(m)
                        .font(text_px(10.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    }

    header = header
        .child(if open {
            icons::chevron_down(12.0, t.fg_tertiary)
        } else {
            icons::chevron_right(12.0, t.fg_tertiary)
        })
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            chrome::toggle_key(st, &sid, &k_toggle);
        });

    let mut card = col()
        .key(format!("session/{}/vision/{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(header);

    if open {
        if !caption.trim().is_empty() {
            card = card.child(
                text(caption.trim())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap()
                    .selectable(true),
            );
        }
        if let Some(path) = image_path.filter(|p| !p.trim().is_empty()) {
            let path_copy = path.to_string();
            let fname = path.rsplit('/').next().unwrap_or(path);
            card = card.child(
                row()
                    .key(format!("session/{}/vision-path/{}", ctx.session_id, entry.id))
                    .role("button")
                    .label(format!("Copy image path {fname}"))
                    .items_center()
                    .gap(6.0)
                    .px(8.0)
                    .py(5.0)
                    .radius(radius::SM)
                    .fill(t.bg_layer_2.alpha(0.6))
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .help(path)
                    .child(icons::image(12.0, t.fg_secondary))
                    .child(
                        text(fname)
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_primary)
                            .truncate()
                            .min_w(0.0),
                    )
                    .child(icons::copy(11.0, t.fg_tertiary))
                    .on_press(move |_st: &mut State, tx: &mut Tx| {
                        tx.copy(path_copy.clone());
                    }),
            );
        }
    }

    card
}

// ---------------------------------------------------------------------------
// `Interrupted` (`Message.tsx` inline interrupted row)
// ---------------------------------------------------------------------------

fn view_interrupted(
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    reason: Option<&str>,
) -> El {
    let t = tok(cx);
    let label = match reason.filter(|r| !r.trim().is_empty()) {
        Some(r) => format!("Interrupted — {r}"),
        None => "Interrupted".to_string(),
    };
    row()
        .key(format!("session/{}/interrupted/{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .py(4.0)
        .child(el().h(1.0).grow(1.0).fill(t.border_subtle))
        .child(
            row()
                .items_center()
                .gap(5.0)
                .px(8.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(icons::ban(11.0, t.fg_tertiary))
                .child(
                    text(label)
                        .font(text_px(11.0, 14.0, weight::NORMAL).italic())
                        .color(t.fg_tertiary),
                ),
        )
        .child(el().h(1.0).grow(1.0).fill(t.border_subtle))
}

// ---------------------------------------------------------------------------
// `AdvisorNoteCard` (`AdvisorNoteCard.tsx`)
// ---------------------------------------------------------------------------

fn view_advisory(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    body: &str,
    model: Option<&str>,
    kind: &str,
) -> El {
    let t = tok(cx);
    let disc_key = format!("advisory/{}", entry.id);
    let open = chrome::is_expanded(s, ctx.session_id, &disc_key);
    let sid = ctx.session_id.to_string();
    let k_toggle = disc_key.clone();

    let (tint_bg, tint_border, tint_fg) = match kind.to_ascii_lowercase().as_str() {
        "warn" | "warning" | "caution" => (
            t.status_warning_bg,
            t.status_warning_border.alpha(0.45),
            t.status_warning_fg,
        ),
        "error" | "danger" | "blocker" => (
            t.status_danger_bg,
            t.status_danger_border.alpha(0.45),
            t.status_danger_fg,
        ),
        _ => (
            t.status_info_bg,
            t.status_info_border.alpha(0.4),
            t.status_info_fg,
        ),
    };

    let short_model = model
        .filter(|m| !m.trim().is_empty())
        .map(|m| m.rsplit('/').next().unwrap_or(m));
    let badge_text = if kind.trim().is_empty() {
        "Advisor"
    } else {
        kind.trim()
    };
    let preview = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Advisor note");

    let mut header = row()
        .key(format!(
            "session/{}/advisory-hdr/{}",
            ctx.session_id, entry.id
        ))
        .role("button")
        .label("Toggle advisor note")
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .child(icons::hat_glasses(14.0, tint_fg))
        .child(
            el()
                .px(6.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(tint_border.alpha(0.25))
                .child(
                    text(badge_text)
                        .font(text_px(10.0, 14.0, weight::SEMIBOLD))
                        .color(tint_fg),
                ),
        );

    if let Some(m) = short_model {
        header = header.child(
            text(m)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    if !open {
        header = header.child(
            text(preview)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .truncate()
                .min_w(0.0)
                .grow(1.0),
        );
    } else {
        header = header.child(spacer());
    }

    header = header
        .child(if open {
            icons::chevron_down(12.0, t.fg_tertiary)
        } else {
            icons::chevron_right(12.0, t.fg_tertiary)
        })
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            chrome::toggle_key(st, &sid, &k_toggle);
        });

    let mut card = col()
        .key(format!("session/{}/advisory/{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(radius::MD)
        .fill(tint_bg)
        .border(1.0, tint_border)
        .child(header);

    if open {
        let search_query = s
            .session
            .slices
            .get(ctx.session_id)
            .filter(|sl| sl.search_open && !sl.search_query.trim().is_empty())
            .map(|sl| sl.search_query.as_str());
        let memo_id = format!(
            "session/{}/{}/advisory-md-wrap/{}",
            ctx.session_id, ctx.pane_leaf, entry.id
        );
        let version = (
            ctx.session_id,
            entry.id.as_str(),
            body.len(),
            citations::key_hash(body),
            search_query,
            cx.system_dark(),
        );
        let md_wrap = rune::memo(memo_id, version, || {
            let md = Markdown::new(body)
                .key(format!(
                    "session/{}/advisory-md/{}",
                    ctx.session_id, entry.id
                ))
                .selectable(true)
                .scroll_wide(true)
                .wrap_anywhere(true)
                .on_link_key("theuth-href")
                .on_link_tx::<State>(|st, href, tx| {
                    citations::open_theuth_href(st, href, tx);
                })
                .build(&kit(cx));
            el().w_full().min_w(0.0).child(md)
        });
        card = card.child(md_wrap);
    }

    card
}

// ---------------------------------------------------------------------------
// `StreamNoteRow` (`StreamNoteRow.tsx`: `SiblingNote` + `StreamDone`)
// ---------------------------------------------------------------------------

fn stream_mineral_color(t: &Tok, stream_id: &str) -> Color {
    let palette = [
        t.project_faience,
        t.project_lapis,
        t.project_malachite,
        t.project_ochre,
        t.project_plum,
        t.project_nile,
        t.project_umber,
        t.project_sand,
    ];
    let idx = (citations::key_hash(stream_id) as usize) % palette.len();
    palette[idx]
}

fn open_stream_drawer(s: &mut State, session_id: &str, stream_id: &str) {
    let st = s
        .status
        .streams
        .entry(session_id.to_string())
        .or_default();
    st.open_stream_id = Some(stream_id.to_string());
}

fn view_sibling_note(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    from_stream: &str,
    body: &str,
) -> El {
    let t = tok(cx);
    let accent = stream_mineral_color(&t, from_stream);
    let stream_label = s
        .status
        .streams
        .get(ctx.session_id)
        .and_then(|st| st.streams.iter().find(|r| r.stream_id == from_stream))
        .map(|r| r.label.as_str())
        .filter(|l| !l.trim().is_empty())
        .unwrap_or(from_stream);

    let sid = ctx.session_id.to_string();
    let st_id = from_stream.to_string();

    let clauses: Vec<&str> = body
        .split(';')
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .collect();

    let mut content = col().min_w(0.0).grow(1.0).gap(3.0);
    if clauses.len() <= 1 {
        content = content.child(citations::view_task_key_text(s, cx, body.trim()));
    } else {
        for clause in clauses {
            content = content.child(citations::view_task_key_text(s, cx, clause));
        }
    }

    row()
        .key(format!(
            "session/{}/sibling-note/{}",
            ctx.session_id, entry.id
        ))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(10.0)
        .px(12.0)
        .py(8.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .border_sides([1.0, 1.0, 1.0, 3.0], accent)
        .child(
            row()
                .key(format!(
                    "session/{}/sibling-pill/{}",
                    ctx.session_id, entry.id
                ))
                .role("button")
                .label(format!("Inspect stream {stream_label}"))
                .items_center()
                .gap(4.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(accent.alpha(0.16))
                .hover_fill(accent.alpha(0.28))
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(icons::zap(11.0, accent))
                .child(
                    text(stream_label)
                        .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                        .color(accent),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    open_stream_drawer(st, &sid, &st_id);
                }),
        )
        .child(content)
}

fn view_stream_done(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    stream_id: &str,
    summary: Option<&str>,
) -> El {
    let t = tok(cx);
    let accent = stream_mineral_color(&t, stream_id);
    let stream_label = s
        .status
        .streams
        .get(ctx.session_id)
        .and_then(|st| st.streams.iter().find(|r| r.stream_id == stream_id))
        .map(|r| r.label.as_str())
        .filter(|l| !l.trim().is_empty())
        .unwrap_or(stream_id);

    let sid = ctx.session_id.to_string();
    let st_id = stream_id.to_string();

    let mut card = row()
        .key(format!(
            "session/{}/stream-done/{}",
            ctx.session_id, entry.id
        ))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(10.0)
        .px(12.0)
        .py(9.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .border_sides([1.0, 1.0, 1.0, 3.0], accent)
        .child(
            row()
                .items_center()
                .gap(5.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(accent.alpha(0.16))
                .child(icons::check(11.0, accent))
                .child(
                    text(format!("{stream_label} done"))
                        .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                        .color(accent),
                ),
        );

    if let Some(sum) = summary.filter(|m| !m.trim().is_empty()) {
        card = card.child(
            text(sum.trim())
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap()
                .min_w(0.0)
                .grow(1.0),
        );
    } else {
        card = card.child(spacer());
    }

    card.child(
        row()
            .key(format!(
                "session/{}/stream-done-inspect/{}",
                ctx.session_id, entry.id
            ))
            .role("button")
            .label(format!("Inspect stream {stream_label}"))
            .items_center()
            .gap(4.0)
            .px(8.0)
            .py(4.0)
            .radius(radius::SM)
            .fill(t.bg_layer_2.alpha(0.75))
            .hover_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .child(
                text("Inspect")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                open_stream_drawer(st, &sid, &st_id);
            }),
    )
}

// ---------------------------------------------------------------------------
// `MeetingCard` (`MeetingCard.tsx` for `[meeting …]` user transcript batches)
// ---------------------------------------------------------------------------

/// Detects whether a user entry text is a meeting transcript batch (`[meeting …]`).
pub(crate) fn is_meeting_message(text_in: &str) -> bool {
    let trimmed = text_in.trim_start();
    trimmed.starts_with("[meeting")
}

/// Renders a `[meeting …]` user input as a structured meeting transcript card (`MeetingCard.tsx`).
pub(crate) fn view_meeting_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    raw: &str,
) -> El {
    let t = tok(cx);
    let mut lines = raw.trim().lines();
    let header_line = lines.next().unwrap_or("[meeting]");
    let title = header_line
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim();
    let utterance_lines: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).collect();

    let disc_key = format!("meeting/{}", entry.id);
    let expanded = chrome::is_expanded(s, ctx.session_id, &disc_key);
    let sid = ctx.session_id.to_string();
    let k_toggle = disc_key.clone();

    let visible_count = if expanded {
        utterance_lines.len()
    } else {
        utterance_lines.len().min(6)
    };

    let mut body = col().w_full().min_w(0.0).gap(5.0);
    for (idx, line) in utterance_lines.iter().take(visible_count).enumerate() {
        let trimmed = line.trim();
        let (speaker, spoken) = if let Some(rest) = trimmed.strip_prefix("me:") {
            (Some(("me", t.fg_accent)), rest.trim())
        } else if let Some(rest) = trimmed.strip_prefix("them:") {
            (Some(("them", t.project_faience)), rest.trim())
        } else if let Some((spk, rest)) = trimmed.split_once(':') {
            if !spk.is_empty() && spk.len() <= 24 && !spk.contains(' ') {
                (Some((spk, t.fg_secondary)), rest.trim())
            } else {
                (None, trimmed)
            }
        } else {
            (None, trimmed)
        };

        let mut urow = row()
            .key(format!(
                "session/{}/meeting-line/{}/{idx}",
                ctx.session_id, entry.id
            ))
            .w_full()
            .min_w(0.0)
            .gap(8.0);

        if let Some((spk, col_ink)) = speaker {
            urow = urow.child(
                text(format!("{spk}:"))
                    .font(text_xs_mono(weight::SEMIBOLD))
                    .color(col_ink)
                    .w(48.0),
            );
        }
        urow = urow.child(
            text(spoken)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_primary)
                .wrap()
                .selectable(true)
                .min_w(0.0)
                .grow(1.0),
        );
        body = body.child(urow);
    }

    let mut card = col()
        .key(format!("session/{}/meeting/{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .child(icons::mic(13.0, t.fg_accent))
                .child(
                    text(title)
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .truncate()
                        .min_w(0.0)
                        .grow(1.0),
                )
                .child(
                    text(format!("{} lines", utterance_lines.len()))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        )
        .child(body);

    if utterance_lines.len() > 6 {
        let more_label = if expanded {
            "Show less".to_string()
        } else {
            format!("Show all {} lines", utterance_lines.len())
        };
        card = card.child(
            row()
                .key(format!(
                    "session/{}/meeting-more/{}",
                    ctx.session_id, entry.id
                ))
                .role("button")
                .label(more_label.clone())
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(3.0)
                .radius(radius::SM)
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(
                    text(more_label)
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_accent),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    chrome::toggle_key(st, &sid, &k_toggle);
                }),
        );
    }

    card
}

// ---------------------------------------------------------------------------
// `LongText` (`LongText.tsx`: 8-line fold + `Show all` / `Show less` + copy)
// ---------------------------------------------------------------------------

const LONG_TEXT_LINES: usize = 8;
const LONG_TEXT_CHARS: usize = 700;

/// Renders user text with automatic 8-line folding (`LongText.tsx`) and inline `TaskKeyText`.
pub(crate) fn view_long_text(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    entry_id: &str,
    src: &str,
) -> El {
    let t = tok(cx);
    let line_count = src.lines().count();
    let is_long = line_count > LONG_TEXT_LINES || src.len() > LONG_TEXT_CHARS;

    if !is_long {
        return citations::view_task_key_text(s, cx, src);
    }

    let disc_key = format!("long-text/{entry_id}");
    let expanded = chrome::is_expanded(s, session_id, &disc_key);
    let sid = session_id.to_string();
    let k_toggle = disc_key.clone();

    let display: String = if expanded {
        src.to_string()
    } else {
        let mut taken = src
            .lines()
            .take(LONG_TEXT_LINES)
            .collect::<Vec<_>>()
            .join("\n");
        if taken.len() > LONG_TEXT_CHARS {
            let cut = taken
                .char_indices()
                .take_while(|(idx, _)| *idx < LONG_TEXT_CHARS)
                .last()
                .map(|(idx, ch)| idx + ch.len_utf8())
                .unwrap_or(taken.len());
            taken.truncate(cut);
        }
        format!("{taken}…")
    };

    let toggle_label = if expanded {
        "Show less".to_string()
    } else if line_count > LONG_TEXT_LINES {
        format!("Show all ({line_count} lines)")
    } else {
        "Show all".to_string()
    };

    col()
        .key(format!("session/{session_id}/long-text/{entry_id}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(citations::view_task_key_text(s, cx, &display))
        .child(
            row()
                .key(format!("session/{session_id}/long-text-btn/{entry_id}"))
                .role("button")
                .label(toggle_label.clone())
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .hover_fill(t.bg_layer_2.alpha(0.65))
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(if expanded {
                    icons::chevron_up(12.0, t.fg_secondary)
                } else {
                    icons::chevron_down(12.0, t.fg_secondary)
                })
                .child(
                    text(toggle_label)
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    chrome::toggle_key(st, &sid, &k_toggle);
                }),
        )
}
