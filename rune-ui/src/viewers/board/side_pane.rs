//! Board SidePane, board Excerpt frame, LiveChip, and LiveWindow
//! (`SidePane.tsx` + `Excerpt.tsx`, Design 71 M2, M4, M6, M11).
//!
//! Displays the currently pinned code anchor — either by showing the covering
//! excerpt block in full (with active-line cross-highlighting and drift chip) or
//! by fetching live working-tree lines via `code.locate`.
//!
//! Owned by lane `viewer-board`.

use rune::{col, el, rich, row, text, Cursor, Cx, El, ScrollSpec, TextStyle, Tx};
use rune_kit::syntax::SyntaxTheme;

use crate::app::State;
use crate::icons;
use crate::session::surface::registry::with_builtin_highlighter;
use crate::theme::{font, tok};
use crate::theme_kit::kit;
use crate::wire::types::{LocateStatus, Located};

use super::anchors::{
    active_of, contains, format_anchor, intersect, Anchor, ElementKind, PinnedAnchor,
    RegisteredAnchor,
};
use super::ask::{ask_board, place_of_pin};
use super::blocks::{
    excerpt_lines, excerpts_of, memoized_blocks, plain_text, BoardExcerpt, DocBlock, ExcerptProps,
};
use super::live::{
    chip_text, ensure_locate, excerpt_key, lang_of, project_root_for, to_locate,
};
use super::{PANE_MAX, PANE_MIN};

/// Line cap for inline excerpts before showing `"Show all N lines"` (`Excerpt.tsx`).
pub const EXCERPT_COLLAPSE_LIMIT: usize = 18;

#[inline]
fn mono(size: f32, lh: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh).mono()
}

#[inline]
fn tnum(style: TextStyle) -> TextStyle {
    style.features("'tnum' 1")
}

/// Find the first board excerpt that completely covers `anchor` (`coveringExcerpt` in `SidePane.tsx`).
pub fn covering_excerpt<'a>(
    excerpts: &'a [BoardExcerpt],
    anchor: &Anchor,
) -> Option<&'a BoardExcerpt> {
    excerpts.iter().find(|e| contains(&e.anchor, anchor))
}

/// Render the M6 drift chip (`changed`, `moved → L..`, `missing`) and optional `"show current"` toggle.
pub fn view_live_chip(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    cache_key: &str,
    loc: &Located,
) -> Option<El> {
    let label = chip_text(loc)?;
    let t = tok(cx);
    let is_missing = loc.status == LocateStatus::Missing;
    let fg = if is_missing {
        t.destructive
    } else {
        t.status_warning_fg
    };
    let bg = fg.alpha(0.12);
    let border = fg.alpha(0.32);

    let showing_current = s
        .viewers
        .board
        .by_doc
        .get(doc_id)
        .map(|u| u.excerpt_show_current.contains(cache_key))
        .unwrap_or(false);

    let mut strip = row().items_center().gap(6.0).child(
        el()
            .px(6.0)
            .py(1.5)
            .radius(4.0)
            .fill(bg)
            .border(1.0, border)
            .child(
                text(label)
                    .font(mono(10.5, 14.0, 500.0))
                    .color(fg),
            ),
    );

    if loc.text.is_some() {
        let doc_toggle = doc_id.to_owned();
        let key_toggle = cache_key.to_owned();
        strip = strip.child(
            el()
                .key(format!("board-live-toggle-{doc_id}-{cache_key}"))
                .px(6.0)
                .py(1.5)
                .radius(4.0)
                .border(1.0, t.border_subtle)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_3)
                .child(
                    text(if showing_current {
                        "show quoted"
                    } else {
                        "show current"
                    })
                    .font(mono(10.5, 14.0, 500.0))
                    .color(t.fg_secondary),
                )
                .on_press(move |s: &mut State| {
                    let ui = s.viewers.board.ui_mut(&doc_toggle);
                    if !ui.excerpt_show_current.remove(&key_toggle) {
                        ui.excerpt_show_current.insert(key_toggle.clone());
                    }
                }),
        );
    }

    Some(strip)
}

/// Render a board code Excerpt frame with syntax highlighting, 42 px line-number gutter,
/// marked-line and active-anchor cross-highlighting, live drift chip, Copy button, and row-click pinning.
#[allow(clippy::too_many_arguments)]
pub fn view_board_excerpt(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block_id: &str,
    ex: &ExcerptProps,
    live_key: &str,
    badge: Option<&str>,
    full: bool,
    active_override: Option<&Anchor>,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let ui = s.viewers.board.by_doc.get(doc_id);
    let loc = ui.and_then(|u| u.live.get(live_key));
    let show_current = ui
        .map(|u| u.excerpt_show_current.contains(live_key))
        .unwrap_or(false)
        && loc.and_then(|l| l.text.as_ref()).is_some();

    let (start_line, raw_lines): (u32, Vec<String>) = if show_current {
        let l = loc.unwrap();
        (
            l.start,
            l.text
                .as_deref()
                .unwrap_or("")
                .split('\n')
                .map(str::to_owned)
                .collect(),
        )
    } else {
        (
            ex.start,
            excerpt_lines(&ex.text)
                .into_iter()
                .map(str::to_owned)
                .collect(),
        )
    };

    let end_line = if raw_lines.is_empty() {
        start_line
    } else {
        start_line
            .saturating_add(raw_lines.len() as u32)
            .saturating_sub(1)
    };

    let lang = ex
        .lang
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| lang_of(&ex.path));

    let expanded = full
        || ui
            .map(|u| u.excerpt_expanded.contains(block_id))
            .unwrap_or(false);
    let total_lines = raw_lines.len();
    let visible_lines = if expanded {
        total_lines
    } else {
        total_lines.min(EXCERPT_COLLAPSE_LIMIT)
    };

    let active_anchor = active_override.cloned().or_else(|| {
        ui.and_then(|u| active_of(&u.anchors).cloned())
            .or_else(|| ui.and_then(|u| u.effective_pinned().map(|p| p.anchor)))
    });
    let active_range = active_anchor.as_ref().and_then(|a| {
        if let Anchor::Code { path, .. } = a {
            if path == &ex.path {
                return intersect(a, (start_line, end_line));
            }
        }
        None
    });

    let range_label = if end_line > start_line {
        format!("{}:{}-{}", ex.path, start_line, end_line)
    } else {
        format!("{}:{}", ex.path, start_line)
    };

    let copied_key = format!("excerpt:{block_id}:{live_key}");
    let is_copied = ui
        .and_then(|u| u.copied_key.as_deref())
        .map(|k| k == copied_key)
        .unwrap_or(false);

    let mut header_left = row()
        .items_center()
        .gap(6.0)
        .grow(1.0)
        .min_w(0.0)
        .child(
            text(range_label)
                .font(mono(11.5, 16.0, 500.0))
                .color(t.fg_primary)
                .truncate_middle(),
        );

    if let Some(ref sym) = ex.symbol {
        if !sym.trim().is_empty() {
            header_left = header_left
                .child(text("·").font(mono(11.5, 16.0, 400.0)).color(t.fg_tertiary))
                .child(
                    text(sym.clone())
                        .font(mono(11.5, 16.0, 400.0))
                        .color(t.fg_secondary)
                        .truncate(),
                );
        }
    }

    if let Some(b) = badge {
        header_left = header_left.child(
            el()
                .px(6.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.fg_accent.alpha(if dark { 0.16 } else { 0.10 }))
                .child(
                    text(b.to_owned())
                        .font(mono(10.0, 14.0, 500.0))
                        .color(t.fg_accent),
                ),
        );
    }

    let mut header_right = row().items_center().gap(6.0).shrink_by(0.0);
    if let Some(loc) = loc {
        if let Some(chip) = view_live_chip(s, cx, doc_id, live_key, loc) {
            header_right = header_right.child(chip);
        }
    }

    if !lang.is_empty() {
        header_right = header_right.child(
            text(lang.to_owned())
                .font(mono(10.5, 14.0, 400.0))
                .color(t.fg_tertiary),
        );
    }

    let copy_text = raw_lines.join("\n");
    let doc_copy = doc_id.to_owned();
    let copied_key_owned = copied_key.clone();
    header_right = header_right.child(
        row()
            .key(format!("board-ex-copy-{doc_id}-{block_id}-{live_key}"))
            .items_center()
            .gap(4.0)
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_3)
            .help("Copy code")
            .child(if is_copied {
                icons::check(11.5, t.status_success_fg)
            } else {
                icons::copy(11.5, t.fg_tertiary)
            })
            .child(
                text(if is_copied { "Copied" } else { "Copy" })
                    .font(mono(10.5, 14.0, 500.0))
                    .color(if is_copied {
                        t.status_success_fg
                    } else {
                        t.fg_secondary
                    }),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.copy(copy_text.clone());
                s.viewers.board.ui_mut(&doc_copy).copied_key = Some(copied_key_owned.clone());
            }),
    );

    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(12.0)
        .py(7.0)
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(header_left)
        .child(header_right);

    let k = kit(cx);
    let syn_theme = SyntaxTheme::from_kit(&k);
    let marker_tint = t.fg_accent.alpha(if dark { 0.14 } else { 0.08 });
    let active_tint = t.fg_accent.alpha(if dark { 0.24 } else { 0.16 });

    let code_body = with_builtin_highlighter(|hl| {
        let mut body = col().w_full().py(6.0).scroll_x();
        let lang_opt = (!lang.is_empty()).then_some(lang);
        for (idx, line_text) in raw_lines.iter().take(visible_lines).enumerate() {
            let ln = start_line.saturating_add(idx as u32);
            let is_active = active_range
                .map(|(a, b)| ln >= a && ln <= b)
                .unwrap_or(false);
            let is_marked =
                !show_current && ex.mark.iter().any(|&(a, b)| ln >= a && ln <= b);

            let tokens = hl.highlight(lang_opt, line_text);
            let spans = syn_theme.spans(&tokens, 0);
            let line_el = if spans.is_empty() {
                text(if line_text.is_empty() {
                    " ".to_owned()
                } else {
                    line_text.clone()
                })
                .font(mono(12.5, 19.0, 400.0))
                .color(t.fg_primary)
                .nowrap()
                .selectable(true)
            } else {
                rich(line_text.as_str(), spans)
                    .font(mono(12.5, 19.0, 400.0))
                    .color(t.fg_primary)
                    .nowrap()
                    .selectable(true)
            };

            let doc_pin = doc_id.to_owned();
            let path_pin = ex.path.clone();
            let blk_pin = block_id.to_owned();
            let line_claim = line_text.trim().to_owned();

            let mut row_el = row()
                .key(format!("board-ex-ln-{block_id}-{ln}"))
                .w_full()
                .items_start()
                .gap(12.0)
                .pr(12.0)
                .py(1.0)
                .cursor(Cursor::Pointer)
                .hover_fill(if is_active {
                    active_tint
                } else {
                    t.fg_accent.alpha(0.05)
                })
                .on_press(move |s: &mut State| {
                    let anchor = Anchor::code(path_pin.clone(), Some((ln, ln)));
                    let formatted = format_anchor(&anchor);
                    let by = format!("excerpt:{blk_pin}:L{ln}");
                    let ui = s.viewers.board.ui_mut(&doc_pin);
                    ui.anchors.register(
                        by.clone(),
                        RegisteredAnchor {
                            anchor: anchor.clone(),
                            kind: ElementKind::Excerpt,
                            block_id: blk_pin.clone(),
                        },
                    );
                    ui.anchors.pin(
                        anchor,
                        by,
                        (!line_claim.is_empty()).then_some(line_claim.clone()),
                    );
                    ui.side_pane_open = true;
                    ui.active_anchor = Some(formatted);
                });

            if is_active {
                row_el = row_el
                    .fill(active_tint)
                    .border_sides([0.0, 0.0, 0.0, 2.0], t.fg_accent)
                    .pl(10.0);
            } else if is_marked {
                row_el = row_el
                    .fill(marker_tint)
                    .border_sides([0.0, 0.0, 0.0, 2.0], t.fg_accent.alpha(0.65))
                    .pl(10.0);
            } else {
                row_el = row_el.pl(12.0);
            }

            row_el = row_el
                .child(
                    row()
                        .w(42.0)
                        .shrink_by(0.0)
                        .justify_end()
                        .child(
                            text(ln.to_string())
                                .font(tnum(mono(11.0, 19.0, 400.0)))
                                .color(if is_active || is_marked {
                                    t.fg_accent
                                } else {
                                    t.fg_tertiary
                                }),
                        ),
                )
                .child(line_el);

            body = body.child(row_el);
        }
        body
    });

    let mut frame = col()
        .w_full()
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(header)
        .child(code_body);

    if !full && total_lines > EXCERPT_COLLAPSE_LIMIT {
        let doc_exp = doc_id.to_owned();
        let blk_exp = block_id.to_owned();
        frame = frame.child(
            row()
                .key(format!("board-ex-expand-{doc_id}-{block_id}"))
                .w_full()
                .justify_center()
                .py(6.0)
                .fill(t.bg_layer_2)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_3)
                .child(
                    text(if expanded {
                        "Show fewer lines".to_owned()
                    } else {
                        format!("Show all {total_lines} lines")
                    })
                    .font(mono(11.0, 15.0, 500.0))
                    .color(t.fg_secondary),
                )
                .on_press(move |s: &mut State| {
                    let ui = s.viewers.board.ui_mut(&doc_exp);
                    if !ui.excerpt_expanded.remove(&blk_exp) {
                        ui.excerpt_expanded.insert(blk_exp.clone());
                    }
                }),
        );
    }

    if let Some(ref cap) = ex.caption {
        if !cap.trim().is_empty() {
            return col()
                .w_full()
                .gap(6.0)
                .child(frame)
                .child(
                    text(cap.clone())
                        .font(TextStyle::new(12.5, 400.0).lh(18.0).family(font::SANS))
                        .color(t.fg_tertiary)
                        .px(2.0),
                );
        }
    }

    frame
}

/// Render a live working-tree source window when a pinned anchor is not covered by any excerpt.
pub fn view_live_window(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    anchor: &Anchor,
    key_prefix: &str,
) -> El {
    let t = tok(cx);
    let Anchor::Code { path, lines } = anchor else {
        return el().w(0.0).h(0.0);
    };

    let live_key = format_anchor(anchor);
    let ui = s.viewers.board.by_doc.get(doc_id);
    let loc = ui.and_then(|u| u.live.get(&live_key));
    let loading = ui.map(|u| u.live.is_loading(&live_key)).unwrap_or(false);
    let err = ui.and_then(|u| u.live.error_for(&live_key));
    let has_root = project_root_for(s, doc_id).is_some();

    if let Some(loc) = loc {
        if let Some(ref txt) = loc.text {
            let ex = ExcerptProps {
                path: path.clone(),
                text: txt.clone(),
                start: loc.start,
                lang: Some(lang_of(path).to_owned()),
                symbol: None,
                caption: None,
                mark: Vec::new(),
            };
            return view_board_excerpt(
                s,
                cx,
                doc_id,
                &format!("live-{key_prefix}"),
                &ex,
                &live_key,
                Some("live from the working tree"),
                true,
                Some(anchor),
            );
        }
        if loc.status == LocateStatus::Missing {
            return view_placeholder_card(
                cx,
                doc_id,
                &live_key,
                anchor,
                "Missing from the working tree",
                &format!("{live_key} could not be found in the bound project."),
                has_root,
                true,
            );
        }
    }

    if loading {
        return el()
            .w_full()
            .padding(16.0)
            .radius(8.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                text(format!("Loading {live_key} from the working tree…"))
                    .font(mono(12.0, 18.0, 400.0))
                    .color(t.fg_secondary),
            );
    }

    if let Some(msg) = err {
        return view_placeholder_card(
            cx,
            doc_id,
            &live_key,
            anchor,
            "Unable to load live source",
            msg,
            has_root,
            true,
        );
    }

    if !has_root {
        let range = match lines {
            Some((a, b)) if b > a => format!("{path}:{a}-{b}"),
            Some((a, _)) => format!("{path}:{a}"),
            None => path.clone(),
        };
        return view_placeholder_card(
            cx,
            doc_id,
            &live_key,
            anchor,
            "No inline excerpt covers this anchor",
            &format!("Bind this board to a project to inspect {range} live from the working tree."),
            false,
            false,
        );
    }

    view_placeholder_card(
        cx,
        doc_id,
        &live_key,
        anchor,
        "Not quoted in an inline excerpt",
        &format!("Load {live_key} directly from the working tree."),
        true,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn view_placeholder_card(
    cx: &mut Cx<State>,
    doc_id: &str,
    live_key: &str,
    anchor: &Anchor,
    title: &str,
    detail: &str,
    can_fetch: bool,
    is_error: bool,
) -> El {
    let t = tok(cx);
    let mut card = col()
        .w_full()
        .min_w(0.0)
        .padding(16.0)
        .gap(8.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, if is_error { t.destructive.alpha(0.35) } else { t.border_subtle })
        .child(
            text(title.to_owned())
                .w_full()
                .min_w(0.0)
                .wrap()
                .font(TextStyle::new(13.0, 600.0).lh(18.0).family(font::SANS))
                .color(if is_error { t.destructive } else { t.fg_primary }),
        )
        .child(
            text(detail.to_owned())
                .w_full()
                .min_w(0.0)
                .wrap()
                .font(TextStyle::new(12.5, 400.0).lh(18.0).family(font::SANS))
                .color(t.fg_secondary),
        );

    if can_fetch {
        if let Some(req) = to_locate(anchor) {
            let doc_fetch = doc_id.to_owned();
            let key_fetch = live_key.to_owned();
            card = card.child(
                row()
                    .key(format!("board-live-fetch-{doc_id}-{live_key}"))
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(5.0)
                    .radius(6.0)
                    .fill(t.bg_layer_2)
                    .border(1.0, t.border_default)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_3)
                    .child(icons::refresh_cw(12.0, t.fg_secondary))
                    .child(
                        text(if is_error { "Retry" } else { "Load live source" })
                            .font(mono(11.5, 15.0, 500.0))
                            .color(t.fg_primary),
                    )
                    .on_press(move |s: &mut State| {
                        let ui = s.viewers.board.ui_mut(&doc_fetch);
                        ui.live.entries.remove(&key_fetch);
                        ui.live.errors.remove(&key_fetch);
                        ensure_locate(s, &doc_fetch, key_fetch.clone(), req.clone());
                    }),
            );
        }
    }

    card
}

/// Render the pinned body for either SidePane or Tour stop cards (covering excerpt or LiveWindow).
pub fn view_anchor_body(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    anchor: &Anchor,
    blocks: &[DocBlock],
    excerpts: &[BoardExcerpt],
    key_prefix: &str,
) -> El {
    let t = tok(cx);
    match anchor {
        Anchor::Code { .. } => {
            if let Some(ex) = covering_excerpt(excerpts, anchor) {
                let lk = excerpt_key(&ex.props);
                view_board_excerpt(
                    s,
                    cx,
                    doc_id,
                    &ex.block_id,
                    &ex.props,
                    &lk,
                    None,
                    true,
                    Some(anchor),
                )
            } else {
                view_live_window(s, cx, doc_id, anchor, key_prefix)
            }
        }
        Anchor::Block { id } => {
            let summary = blocks
                .iter()
                .find(|b| &b.id == id)
                .map(|b| plain_text(b.inline_content()))
                .unwrap_or_else(|| format!("Block #{id}"));
            let target = id.clone();
            col()
                .w_full()
                .min_w(0.0)
                .padding(16.0)
                .gap(10.0)
                .radius(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(
                    text(format!("Block anchor #{id}"))
                        .font(mono(11.5, 16.0, 500.0))
                        .color(t.fg_tertiary),
                )
                .child(
                    text(summary)
                        .w_full()
                        .min_w(0.0)
                        .wrap()
                        .font(TextStyle::new(13.5, 400.0).lh(20.0).family(font::SERIF))
                        .color(t.fg_primary)
                        .max_lines(6),
                )
                .child(
                    row()
                        .items_center()
                        .gap(5.0)
                        .px(10.0)
                        .py(5.0)
                        .radius(6.0)
                        .fill(t.bg_layer_2)
                        .border(1.0, t.border_default)
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.bg_layer_3)
                        .child(icons::external_link(12.0, t.fg_secondary))
                        .child(
                            text("Jump to block")
                                .font(mono(11.5, 15.0, 500.0))
                                .color(t.fg_primary),
                        )
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            tx.scroll_key_to(format!("board-block-{target}"), 64.0);
                        }),
                )
        }
    }
}

/// Frozen public seam: render the Board SidePane (right pane on desktop, bottom sheet `<= 1080 px`).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let (win_w, win_h) = cx.window_size();
    let narrow = win_w <= 1080.0;

    let ui = s.viewers.board.by_doc.get(doc_id);
    let width = ui
        .map(|u| u.side_pane_width.clamp(PANE_MIN, PANE_MAX))
        .unwrap_or(super::PANE_DEFAULT);
    let pinned: Option<PinnedAnchor> = ui.and_then(|u| u.effective_pinned());

    let blocks = s
        .doc_sync
        .channels
        .get(doc_id)
        .map(|ch| memoized_blocks(doc_id, &ch.doc, ch.revision))
        .unwrap_or_default();
    let excerpts = excerpts_of(&blocks);

    let mut header = col()
        .w_full()
        .gap(4.0)
        .px(16.0)
        .py(12.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .fill(t.bg_page);

    if let Some(ref pin) = pinned {
        let anchor_str = format_anchor(&pin.anchor);
        let claim = pin
            .claim
            .as_deref()
            .filter(|c| !c.trim().is_empty())
            .unwrap_or(&anchor_str)
            .to_owned();

        let doc_ask = doc_id.to_owned();
        let pin_for_ask = pin.clone();
        let doc_close = doc_id.to_owned();
        let doc_copy = doc_id.to_owned();
        let anchor_copy = anchor_str.clone();
        let copy_id = format!("side-anchor:{anchor_str}");
        let is_copied = ui
            .and_then(|u| u.copied_key.as_deref())
            .map(|k| k == copy_id)
            .unwrap_or(false);

        let top_row = row()
            .w_full()
            .items_start()
            .justify_between()
            .gap(8.0)
            .child(
                text(claim)
                    .font(TextStyle::new(13.5, 600.0).lh(19.0).family(font::SANS))
                    .color(t.fg_primary)
                    .max_lines(2)
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                row()
                    .items_center()
                    .gap(4.0)
                    .shrink_by(0.0)
                    .child(
                        row()
                            .key(format!("board-side-ask-{doc_id}"))
                            .items_center()
                            .gap(4.0)
                            .px(7.0)
                            .py(4.0)
                            .radius(6.0)
                            .fill(t.bg_layer_2)
                            .border(1.0, t.border_subtle)
                            .cursor(Cursor::Pointer)
                            .hover_fill(t.bg_layer_3)
                            .help("Ask about this anchor (⌘⇧A)")
                            .label("Ask about this anchor")
                            .child(icons::message_square_quote(12.5, t.fg_secondary))
                            .child(
                                text("Ask")
                                    .font(mono(11.0, 14.0, 500.0))
                                    .color(t.fg_primary),
                            )
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                let blocks_now = s
                                    .doc_sync
                                    .channels
                                    .get(&doc_ask)
                                    .map(|ch| memoized_blocks(&doc_ask, &ch.doc, ch.revision))
                                    .unwrap_or_default();
                                let ex_now = excerpts_of(&blocks_now);
                                let reg = s
                                    .viewers
                                    .board
                                    .by_doc
                                    .get(&doc_ask)
                                    .map(|u| u.anchors.registry.clone())
                                    .unwrap_or_default();
                                let place = place_of_pin(&pin_for_ask, &reg, &blocks_now, &ex_now);
                                ask_board(s, &doc_ask, place, tx);
                            }),
                    )
                    .child(
                        el()
                            .key(format!("board-side-close-{doc_id}"))
                            .size(26.0, 26.0)
                            .radius(6.0)
                            .center()
                            .cursor(Cursor::Pointer)
                            .hover_fill(t.bg_layer_2)
                            .help("Close side pane (Esc)")
                            .label("Close side pane")
                            .child(icons::x(14.0, t.fg_secondary))
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                super::unpin_and_restore_focus(s, &doc_close, tx);
                            }),
                    ),
            );

        let sub_row = row()
            .w_full()
            .items_center()
            .justify_between()
            .gap(6.0)
            .child(
                text(anchor_str)
                    .font(mono(11.5, 16.0, 400.0))
                    .color(t.fg_tertiary)
                    .truncate_middle()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                row()
                    .key(format!("board-side-copy-anchor-{doc_id}"))
                    .items_center()
                    .gap(4.0)
                    .px(5.0)
                    .py(2.0)
                    .radius(4.0)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2)
                    .help("Copy anchor reference")
                    .child(if is_copied {
                        icons::check(11.0, t.status_success_fg)
                    } else {
                        icons::copy(11.0, t.fg_tertiary)
                    })
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        tx.copy(anchor_copy.clone());
                        s.viewers.board.ui_mut(&doc_copy).copied_key = Some(copy_id.clone());
                    }),
            );

        header = header.child(top_row).child(sub_row);
    } else {
        let doc_close = doc_id.to_owned();
        header = header.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text("Source & Excerpts")
                        .font(TextStyle::new(13.0, 600.0).lh(18.0).family(font::SANS))
                        .color(t.fg_primary),
                )
                .child(
                    el()
                        .size(26.0, 26.0)
                        .radius(6.0)
                        .center()
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.bg_layer_2)
                        .help("Close side pane (Esc)")
                        .label("Close side pane")
                        .child(icons::x(14.0, t.fg_secondary))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            super::unpin_and_restore_focus(s, &doc_close, tx);
                        }),
                ),
        );
    }

    let body_content = if let Some(ref pin) = pinned {
        view_anchor_body(s, cx, doc_id, &pin.anchor, &blocks, &excerpts, "side")
    } else {
        col()
            .w_full()
            .min_w(0.0)
            .padding(20.0)
            .gap(8.0)
            .items_center()
            .child(icons::book_open(22.0, t.fg_tertiary))
            .child(
                text("Click any code anchor, excerpt line, or diagram unit to inspect it here.")
                    .w_full()
                    .min_w(0.0)
                    .wrap()
                    .font(TextStyle::new(12.5, 400.0).lh(18.0).family(font::SANS))
                    .color(t.fg_tertiary),
            )
    };

    let body = col()
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .padding(16.0)
        .gap(12.0)
        .scroll(ScrollSpec::default())
        .child(body_content);

    let mut pane = col()
        .key(format!("board-side-pane-{doc_id}"))
        .fill(t.bg_page)
        .child(header)
        .child(body);

    if narrow {
        let sheet_h = (win_h * 0.44).clamp(240.0, 440.0);
        pane = pane
            .w_full()
            .h(sheet_h)
            .shrink_by(0.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_default)
            .shadow(-4.0, 16.0, t.fg_primary.alpha(0.12));
    } else {
        pane = pane
            .w(width)
            .h_full()
            .shrink_by(0.0)
            .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle);
    }

    pane
}
