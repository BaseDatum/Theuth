//! Brief summary card component (both meeting `Brief` and cached library `CachedBrief`).
//!
//! Direct port of `crates/desktop/ui/src/components/briefs/BriefCard.tsx` and the card view inside
//! `components/meeting/BriefColumn.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::theme::{radius, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, badge, button_with,
};
use crate::viewers::meetings::store;
use crate::wire::types::{Brief, CachedBrief};

/// Frozen seam signature: renders a per-meeting live/historical [`Brief`] card.
pub fn view(s: &State, cx: &mut Cx<State>, brief: &Brief) -> El {
    view_meeting_brief(s, cx, brief, false, &ViewHost::FullWindow)
}

/// Renders a per-meeting [`Brief`] card with optional cursor ring and cached-brief jump link.
pub fn view_meeting_brief(
    _s: &State,
    cx: &mut Cx<State>,
    brief: &Brief,
    is_cursor: bool,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let border_col = if is_cursor { t.fg_accent } else { t.border };

    let mut meta_row = row().items_center().gap(6.0);
    if let Some(cached_id) = &brief.cached {
        let cid = cached_id.clone();
        let host_c = host.clone();
        meta_row = meta_row.child(
            row()
                .key(format!("meetings/brief-card/cached/{}", brief.id))
                .items_center()
                .gap(3.0)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.viewers.meetings.brief_highlight_id = Some(cid.clone());
                    navigate_in_host(
                        s,
                        &host_c,
                        &format!("/meetings/briefs?highlight={cid}"),
                        tx,
                    );
                })
                .child(
                    text("cached")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_accent),
                ),
        );
    } else {
        meta_row = meta_row.child(
            text(store::brief_source_label(brief.source))
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        );
    }
    meta_row = meta_row
        .child(
            text("\u{00B7}")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        )
        .child(
            text(store::hhmmss(brief.at_ms))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.muted_foreground),
        );

    let mut bullets_col = col().w_full().min_w(0.0).gap(4.0);
    for (idx, b) in brief.bullets.iter().enumerate() {
        bullets_col = bullets_col.child(
            row()
                .key(format!("meetings/brief-card/{}/b/{idx}", brief.id))
                .w_full()
                .min_w(0.0)
                .items_start()
                .gap(6.0)
                .child(
                    text("\u{2022}")
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground)
                        .shrink_by(0.0),
                )
                .child(
                    text(b.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.foreground)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    col()
        .key(format!("meetings/brief-card/{}", brief.id))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .padding(10.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(if is_cursor { 1.5 } else { 1.0 }, border_col)
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(brief.title.clone())
                        .w_full()
                        .min_w(0.0)
                        .wrap()
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.card_foreground),
                )
                .child(meta_row),
        )
        .child(bullets_col)
}

/// Renders a global cached [`CachedBrief`] card for `/meetings/briefs` (`BriefCard.tsx`).
pub fn view_cached(
    _s: &State,
    cx: &mut Cx<State>,
    brief: &CachedBrief,
    highlighted: bool,
) -> El {
    let t = tok(cx);
    let age = store::format_age(&brief.updated_at);
    let uses_text = if brief.uses == 1 {
        "used 1\u{00D7}".to_owned()
    } else {
        format!("used {}\u{00D7}", brief.uses)
    };
    let meta = if age.is_empty() {
        uses_text
    } else {
        format!("{age} \u{00B7} {uses_text}")
    };

    let edit_brief = brief.clone();
    let delete_id = brief.id.clone();

    let header = row()
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(8.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(brief.title.clone())
                        .w_full()
                        .min_w(0.0)
                        .wrap()
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.card_foreground),
                )
                .child(
                    text(meta)
                        .w_full()
                        .min_w(0.0)
                        .truncate()
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(2.0)
                .group_opacity(0.35, 1.0)
                .child(
                    button_with(
                        cx,
                        ButtonContent::Icon(icons::pencil(13.0, t.muted_foreground)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .a11y_label("Edit brief"),
                    )
                    .key(format!("meetings/cached-brief/edit/{}", brief.id))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        store::open_brief_editor(s, Some(&edit_brief));
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Icon(icons::trash_2(13.0, t.destructive)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .a11y_label("Delete brief"),
                    )
                    .key(format!("meetings/cached-brief/delete/{}", brief.id))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        store::delete_cached_brief(s, delete_id.clone());
                    }),
                ),
        );

    let mut bullets_col = col().w_full().min_w(0.0).gap(4.0);
    for (idx, b) in brief.bullets.iter().enumerate() {
        bullets_col = bullets_col.child(
            row()
                .key(format!("meetings/cached-brief/{}/b/{idx}", brief.id))
                .w_full()
                .min_w(0.0)
                .items_start()
                .gap(6.0)
                .child(
                    text("\u{2022}")
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground)
                        .shrink_by(0.0),
                )
                .child(
                    text(b.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.foreground)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    let mut chips = row().w_full().items_center().flex_wrap().gap(4.0);
    for (idx, alias) in brief.aliases.iter().enumerate() {
        chips = chips.child(
            badge(cx, alias.clone(), BadgeVariant::Secondary)
                .key(format!("meetings/cached-brief/{}/alias/{idx}", brief.id)),
        );
    }
    for (idx, tag) in brief.tags.iter().enumerate() {
        let tag_val = tag.clone();
        chips = chips.child(
            badge(cx, format!("#{tag}"), BadgeVariant::Outline)
                .key(format!("meetings/cached-brief/{}/tag/{idx}", brief.id))
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if s.viewers.meetings.brief_tag_filter.as_deref() == Some(tag_val.as_str()) {
                        s.viewers.meetings.brief_tag_filter = None;
                    } else {
                        s.viewers.meetings.brief_tag_filter = Some(tag_val.clone());
                    }
                    store::fetch_cached_briefs(s);
                }),
        );
    }

    let mut card = col()
        .key(format!("meetings/cached-brief/{}", brief.id))
        .hover_group()
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .radius(radius::LG)
        .fill(t.card)
        .border(
            if highlighted { 1.5 } else { 1.0 },
            if highlighted { t.fg_accent } else { t.border },
        )
        .child(header)
        .child(bullets_col);

    if !brief.aliases.is_empty() || !brief.tags.is_empty() {
        card = card.child(chips);
    }
    card
}
