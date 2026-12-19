//! Embedded Web snapshot / live `crate::web` card body.
//!
//! Ported from `crates/desktop/ui/src/components/whiteboard/canvas/cards/WebCard.tsx`.
//! Shows a compact URL bar + static WebKit snapshot/preview by default, with a "Go live" toggle
//! that mounts a real `crate::web` (`WKWebView`) strictly for the single active live card and
//! automatically demotes back to the static snapshot when zoomed out below `LodLevel::Full` or
//! unfocused.
//!
//! Owned by lane `whiteboard-cards`.

#![allow(dead_code)]

use rune::{Align, Cursor, Cx, El, SurfaceFit, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, font, text_px, text_sm, text_xs, tok, weight};
use crate::web::{WebEvent, WebHeight, WebSandbox, WebSource, WebSpec, web_view};
use crate::whiteboard::lod::LodLevel;
use crate::whiteboard::model::{Card, CardKind};

use super::web_live;

/// Favicon/site icon for a `WebCard` header (`WebFavicon` in `WebCard.tsx`).
pub fn web_favicon(t: &Tok, _url: &str) -> El {
    el().w(14.0)
        .h(14.0)
        .center()
        .child(icons::globe(13.0, t.fg_secondary.alpha(0.75)))
}

/// Frozen seam: render a `CardKind::Web` card body across `Schematic`, `Compact`, and `Full` LODs.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, card: &Card, lod: LodLevel) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let raw_url = match &card.kind {
        CardKind::Web { url, .. } => url.as_str(),
        _ => "",
    };

    // Ultra-cheap overview at Schematic LOD: zero WebSurface, zero image decode, auto-demote.
    if lod == LodLevel::Schematic {
        web_live::auto_demote_if_needed(doc_id, &card.id);
        let label = if !card.title.trim().is_empty() {
            card.title.clone()
        } else if !raw_url.is_empty() {
            web_live::host_of(raw_url)
        } else {
            "Web".to_owned()
        };
        return col()
            .key(format!("wb-web-schem:{}:{}", doc_id, card.id))
            .w_full()
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .clip_soft(0.0)
            .fill(t.wb_green.alpha(0.08))
            .center()
            .gap(4.0)
            .px(8.0)
            .py(6.0)
            .child(icons::globe(16.0, t.wb_green.alpha(0.85)))
            .child(
                text(label)
                    .font(text_px(11.0, 15.0, weight::SEMIBOLD))
                    .color(t.fg_primary)
                    .truncate()
                    .max_w_full(),
            );
    }

    let valid_url = web_live::valid_web_url(raw_url);
    let aspect = (card.w as f32) / (card.h as f32).max(1.0);

    // Compact LOD: auto-demote live view and show stored snapshot or clean chip.
    if lod == LodLevel::Compact {
        web_live::auto_demote_if_needed(doc_id, &card.id);
        if let Some(ref u) = valid_url {
            web_live::ensure_snapshot(s, doc_id, &card.id, u, aspect, dark);
        }
        let rt = web_live::runtime_snapshot(doc_id, &card.id);
        if let Some(px) = rt.pixels {
            return el()
                .key(format!("wb-web-compact-snap:{}:{}", doc_id, card.id))
                .w_full()
                .h_full()
                .min_w(0.0)
                .min_h(0.0)
                .clip_soft(0.0)
                .pixels_fit(&px, SurfaceFit::Fill)
                .surface_anchor(Align::Center, Align::Start);
        }
        let host = if raw_url.is_empty() {
            "No URL".to_owned()
        } else {
            web_live::host_of(raw_url)
        };
        return web_info_chip(t, &card.id, if card.title.is_empty() { "Web" } else { &card.title }, &host);
    }

    // Full LOD: URL bar + static snapshot/preview OR single active live `crate::web` surface.
    let is_live = valid_url.is_some() && web_live::should_mount_live(s, doc_id, card, lod);
    if !is_live
        && let Some(ref u) = valid_url
    {
        web_live::ensure_snapshot(s, doc_id, &card.id, u, aspect, dark);
    }
    let rt = web_live::runtime_snapshot(doc_id, &card.id);
    let display_url = rt
        .current_url
        .as_deref()
        .filter(|u| !u.is_empty())
        .unwrap_or(raw_url);
    let host_label = if display_url.is_empty() {
        "No URL".to_owned()
    } else {
        web_live::host_of(display_url)
    };

    let url_bar = build_url_bar(
        t,
        doc_id,
        card,
        valid_url.as_deref(),
        &host_label,
        is_live,
        rt.loading || rt.capturing,
        aspect,
        dark,
    );

    let body = match valid_url {
        None => build_invalid_url_body(t, &card.id, raw_url),
        Some(url) if is_live => build_live_body(cx, t, doc_id, card, &url, &rt, aspect, dark),
        Some(url) => build_snapshot_body(t, doc_id, card, &url, &host_label, &rt),
    };

    col()
        .key(format!("wb-web:{}:{}", doc_id, card.id))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .clip_soft(0.0)
        .fill(t.bg_page)
        .child(url_bar)
        .child(body)
}

#[allow(clippy::too_many_arguments)]
fn build_url_bar(
    t: &Tok,
    doc_id: &str,
    card: &Card,
    valid_url: Option<&str>,
    host_label: &str,
    is_live: bool,
    busy: bool,
    aspect: f32,
    dark: bool,
) -> El {
    let mut bar = row()
        .key(format!("wb-web-bar:{}:{}", doc_id, card.id))
        .w_full()
        .h(30.0)
        .min_w(0.0)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(web_favicon(t, host_label));

    if is_live {
        bar = bar.child(
            el().w(6.0)
                .h(6.0)
                .radius(3.0)
                .fill(t.status_success_fg),
        );
    }

    bar = bar.child(
        text(host_label.to_owned())
            .font(text_px(11.0, 15.0, weight::NORMAL).family(font::MONO))
            .color(t.fg_secondary)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );

    if let Some(url) = valid_url {
        // Refresh snapshot preview button
        let doc_ref = doc_id.to_owned();
        let cid_ref = card.id.clone();
        let url_ref = url.to_owned();
        bar = bar.child(
            el().key(format!("wb-web-refresh:{}:{}", doc_id, card.id))
                .role("button")
                .label("Refresh preview")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w(22.0)
                .h(22.0)
                .radius(6.0)
                .center()
                .hover_fill(t.bg_layer_2)
                .press_fill(t.bg_layer_3)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    web_live::trigger_refresh_snapshot(st, &doc_ref, &cid_ref, &url_ref, aspect, dark);
                })
                .child(icons::refresh_cw(
                    12.0,
                    if busy { t.fg_accent } else { t.fg_secondary },
                )),
        );

        // Go live / Snapshot toggle button
        let doc_live = doc_id.to_owned();
        let cid_live = card.id.clone();
        let next_live = !is_live;
        let toggle_bg = if is_live {
            t.status_success_bg
        } else {
            t.bg_layer_2
        };
        let toggle_border = if is_live {
            t.status_success_border.alpha(0.5)
        } else {
            t.border_subtle
        };
        let toggle_fg = if is_live {
            t.status_success_fg
        } else {
            t.fg_secondary
        };
        let toggle_label = if is_live { "Live" } else { "Go live" };
        let toggle_icon = if is_live {
            icons::eye(11.0, toggle_fg)
        } else {
            icons::play(11.0, toggle_fg)
        };
        bar = bar.child(
            row()
                .key(format!("wb-web-toggle:{}:{}", doc_id, card.id))
                .role("button")
                .label(if is_live {
                    "Switch to static snapshot"
                } else {
                    "Go live"
                })
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .h(20.0)
                .px(6.0)
                .gap(4.0)
                .items_center()
                .radius(9999.0)
                .fill(toggle_bg)
                .border(1.0, toggle_border)
                .hover_fill(if is_live {
                    t.status_success_bg
                } else {
                    t.bg_layer_3
                })
                .press_fill(t.border_default)
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    web_live::set_live(st, &doc_live, &cid_live, next_live);
                    tx.instant();
                })
                .child(toggle_icon)
                .child(
                    text(toggle_label)
                        .font(text_px(10.5, 14.0, weight::MEDIUM))
                        .color(toggle_fg),
                ),
        );

        // Open externally in browser
        let url_open = url.to_owned();
        bar = bar.child(
            el().key(format!("wb-web-open:{}:{}", doc_id, card.id))
                .role("button")
                .label("Open page in browser")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w(22.0)
                .h(22.0)
                .radius(6.0)
                .center()
                .hover_fill(t.bg_layer_2)
                .press_fill(t.bg_layer_3)
                .on_press(move |_st: &mut State, tx: &mut Tx| {
                    let _ = tx.open_url(&url_open);
                })
                .child(icons::external_link(12.0, t.fg_secondary)),
        );
    }

    bar
}

fn build_invalid_url_body(t: &Tok, card_id: &str, raw_url: &str) -> El {
    let mut box_el = col()
        .key(format!("wb-web-invalid:{card_id}"))
        .grow(1.0)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .center()
        .gap(6.0)
        .px(16.0)
        .py(12.0)
        .child(icons::globe(24.0, t.fg_tertiary))
        .child(
            text("This card's address is not a web page (only http and https are shown).")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary)
                .align(Align::Center)
                .wrap()
                .max_w_full(),
        );
    if !raw_url.trim().is_empty() {
        box_el = box_el.child(
            text(raw_url.trim().to_owned())
                .font(text_px(11.0, 15.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_tertiary)
                .truncate()
                .max_w_full(),
        );
    }
    box_el
}

#[allow(clippy::too_many_arguments)]
fn build_live_body(
    cx: &mut Cx<State>,
    t: &Tok,
    doc_id: &str,
    card: &Card,
    valid_url: &str,
    rt: &web_live::WebCardRuntime,
    aspect: f32,
    dark: bool,
) -> El {
    let spec = WebSpec {
        key: web_live::web_slot_key("canvas", doc_id, &card.id),
        source: WebSource::Url(valid_url.to_owned()),
        height: WebHeight::Fill,
        themed: false,
        sandbox: WebSandbox::Browser,
        transparent: false,
    };

    let doc_ev = doc_id.to_owned();
    let cid_ev = card.id.clone();
    let url_ev = valid_url.to_owned();
    let live_el = web_view(&spec, cx, move |st: &mut State, ev: WebEvent, tx: &mut Tx| {
        match ev {
            WebEvent::Loading(loading) => {
                let mut should_snap = false;
                web_live::update_runtime(&doc_ev, &cid_ev, |r| {
                    r.loading = loading;
                    if !loading && !r.shot_after_load {
                        r.shot_after_load = true;
                        should_snap = true;
                    }
                });
                if should_snap {
                    let target_url = web_live::runtime_snapshot(&doc_ev, &cid_ev)
                        .current_url
                        .unwrap_or_else(|| url_ev.clone());
                    web_live::trigger_refresh_snapshot(st, &doc_ev, &cid_ev, &target_url, aspect, dark);
                }
                tx.instant();
            }
            WebEvent::TitleChanged(title) => {
                let trimmed = title.trim().to_owned();
                if !trimmed.is_empty() {
                    web_live::update_runtime(&doc_ev, &cid_ev, |r| {
                        r.page_title = Some(trimmed);
                    });
                    tx.instant();
                }
            }
            WebEvent::UrlChanged(new_url) => {
                let trimmed = new_url.trim().to_owned();
                if !trimmed.is_empty() {
                    web_live::update_runtime(&doc_ev, &cid_ev, |r| {
                        r.current_url = Some(trimmed);
                    });
                    tx.instant();
                }
            }
            WebEvent::LinkClicked(link) => {
                let _ = tx.open_url(&link);
            }
            _ => {}
        }
    });

    let mut container = col()
        .key(format!("wb-web-live-wrap:{}:{}", doc_id, card.id))
        .grow(1.0)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .clip_soft(0.0)
        .child(live_el);

    if let Some(ref err) = rt.load_error {
        container = container.child(
            row()
                .key(format!("wb-web-err:{}:{}", doc_id, card.id))
                .w_full()
                .px(10.0)
                .py(6.0)
                .fill(t.bg_layer_1.alpha(0.92))
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    text(format!("The page could not open here: {err}"))
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    container
}

fn build_snapshot_body(
    t: &Tok,
    doc_id: &str,
    card: &Card,
    valid_url: &str,
    host_label: &str,
    rt: &web_live::WebCardRuntime,
) -> El {
    // Stored snapshot available -> full-bleed object-cover top-aligned image.
    if let Some(ref px) = rt.pixels {
        return el()
            .key(format!("wb-web-snap:{}:{}", doc_id, card.id))
            .grow(1.0)
            .w_full()
            .min_w(0.0)
            .min_h(0.0)
            .clip_soft(0.0)
            .pixels_fit(px, SurfaceFit::Fill)
            .surface_anchor(Align::Center, Align::Start);
    }

    // Fallback static preview card with optional excerpt + "Go live" CTA.
    let title = rt
        .page_title
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (!card.title.trim().is_empty()).then_some(card.title.as_str()))
        .unwrap_or("Web");

    let mut content = col()
        .key(format!("wb-web-preview:{}:{}", doc_id, card.id))
        .grow(1.0)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .clip_soft(0.0)
        .center()
        .gap(6.0)
        .px(16.0)
        .py(12.0)
        .fill(if rt.capturing {
            t.bg_layer_2.alpha(0.45)
        } else {
            t.bg_page
        })
        .child(icons::globe(24.0, t.fg_secondary.alpha(0.7)))
        .child(
            text(title.to_owned())
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate()
                .max_w_full(),
        )
        .child(
            text(if rt.capturing {
                format!("Capturing {host_label}…")
            } else {
                host_label.to_owned()
            })
            .font(text_px(11.0, 15.0, weight::NORMAL))
            .color(t.fg_tertiary)
            .truncate()
            .max_w_full(),
        );

    if !card.body.trim().is_empty() {
        content = content.child(
            text(card.body.trim().to_owned())
                .font(text_px(11.5, 16.0, weight::NORMAL))
                .color(t.fg_secondary)
                .align(Align::Center)
                .wrap()
                .max_lines(3)
                .max_w_full(),
        );
    }

    if let Some(ref err) = rt.load_error {
        content = content.child(
            text(err.clone())
                .font(text_px(10.5, 14.0, weight::NORMAL))
                .color(t.status_danger_fg)
                .truncate()
                .max_w_full(),
        );
    }

    let doc_go = doc_id.to_owned();
    let cid_go = card.id.clone();
    let _url_keep = valid_url;
    content = content.child(
        row()
            .key(format!("wb-web-cta:{}:{}", doc_id, card.id))
            .role("button")
            .label("Go live")
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .mt(4.0)
            .h(26.0)
            .px(10.0)
            .gap(5.0)
            .items_center()
            .radius(9999.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_default)
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .on_press(move |st: &mut State, tx: &mut Tx| {
                web_live::set_live(st, &doc_go, &cid_go, true);
                tx.instant();
            })
            .child(icons::play(11.0, t.fg_accent))
            .child(
                text("Go live")
                    .font(text_px(11.5, 15.0, weight::MEDIUM))
                    .color(t.fg_primary),
            ),
    );

    content
}

fn web_info_chip(t: &Tok, card_id: &str, title: &str, subtitle: &str) -> El {
    col()
        .key(format!("wb-web-chip:{card_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .clip_soft(0.0)
        .center()
        .gap(4.0)
        .px(12.0)
        .py(8.0)
        .child(icons::globe(22.0, t.fg_secondary.alpha(0.7)))
        .child(
            text(title.to_owned())
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate()
                .max_w_full(),
        )
        .child(
            text(subtitle.to_owned())
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate()
                .max_w_full(),
        )
}

/// Inspector sheet web body (`WebSheetBody` in `WebCard.tsx`): clickable URL header + live
/// `crate::web` surface hosted in the `"sheet"` slot.
pub fn view_sheet_body(
    _s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    card: &Card,
    raw_url: &str,
) -> El {
    let t = tok(cx);
    let Some(url) = web_live::valid_web_url(raw_url) else {
        return col()
            .key(format!("wb-web-sheet-invalid:{}", card.id))
            .w_full()
            .h_full()
            .padding(24.0)
            .child(
                text("This card's address is not a web page (only http and https are shown).")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
            );
    };

    let url_link = url.clone();
    let header_link = row()
        .key(format!("wb-web-sheet-link:{}", card.id))
        .role("link")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(6.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .hover_fill(t.bg_layer_1)
        .on_press(move |_st: &mut State, tx: &mut Tx| {
            let _ = tx.open_url(&url_link);
        })
        .child(icons::external_link(15.0, t.fg_accent))
        .child(
            text(url.clone())
                .font(text_sm(weight::NORMAL))
                .color(t.fg_accent)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    let spec = WebSpec {
        key: web_live::web_slot_key("sheet", doc_id, &card.id),
        source: WebSource::Url(url),
        height: WebHeight::Fill,
        themed: false,
        sandbox: WebSandbox::Browser,
        transparent: false,
    };
    let live = web_view(&spec, cx, move |_st: &mut State, ev: WebEvent, tx: &mut Tx| {
        if let WebEvent::LinkClicked(href) = ev {
            let _ = tx.open_url(&href);
        }
    });

    col()
        .key(format!("wb-web-sheet:{}:{}", doc_id, card.id))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(header_link)
        .child(
            col()
                .grow(1.0)
                .w_full()
                .min_w(0.0)
                .min_h(0.0)
                .clip_soft(0.0)
                .child(live),
        )
}
