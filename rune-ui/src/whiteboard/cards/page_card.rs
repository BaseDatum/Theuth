//! Linked Note/Board & HTML Page preview card body.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/cards/PageCard.tsx`
//! and linked Note/Board excerpt preview behavior.
//!
//! Owned by lane `whiteboard-cards`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use rune::{Align, Cx, El, ImageLimits, Pixels, ScrollSpec, SurfaceFit, col, el, row, text};
use rune_kit::Markdown;

use crate::app::State;
use crate::icons;
use crate::rpc::ConnState;
use crate::theme::{Tok, text_px, text_xs, tok, weight};
use crate::theme_kit;
use crate::web::{WebHeight, WebSandbox, WebSource, WebSpec, web_snapshot, web_view};
use crate::whiteboard::lod::LodLevel;
use crate::whiteboard::model::{Card, CardKind, CardState, FrameColour};
use crate::wire::methods;
use crate::wire::types::DocKind;

/// Height of the card header band subtracted from card height when computing a
/// scaled HTML page viewport (`CARD_HEADER` in `PageCard.tsx`).
pub const CARD_HEADER: f32 = 30.0;

/// Device viewport width presets for HTML `page` cards (`PageCard.tsx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DevicePreset {
    #[default]
    Desktop,
    Tablet,
    Mobile,
}

impl DevicePreset {
    pub fn width(self) -> f32 {
        match self {
            Self::Desktop => 1280.0,
            Self::Tablet => 768.0,
            Self::Mobile => 390.0,
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "tablet" | "ipad" => Self::Tablet,
            "mobile" | "phone" => Self::Mobile,
            _ => Self::Desktop,
        }
    }
}

/// Scaled HTML viewport geometry (`viewportFor` in `PageCard.tsx`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageViewport {
    pub view_w: f32,
    pub view_h: f32,
    pub scale: f32,
}

/// Compute virtual viewport dimensions & scale for a card body (`viewportFor` in `PageCard.tsx`).
pub fn page_viewport(card_w: f32, card_h: f32, preset: DevicePreset) -> PageViewport {
    let body_w = card_w.max(1.0);
    let body_h = (card_h - CARD_HEADER).max(1.0);
    let view_w = preset.width().max(1.0);
    let scale = body_w / view_w;
    let view_h = body_h / scale;
    PageViewport {
        view_w,
        view_h,
        scale,
    }
}

/// Translate card-body pixel coordinates into virtual page coordinates (`pagePoint` in `PageCard.tsx`).
pub fn page_point(x: f32, y: f32, scale: f32) -> (f32, f32) {
    let s = if scale.abs() < f32::EPSILON {
        1.0
    } else {
        scale
    };
    ((x / s).round(), (y / s).round())
}

// ---------------------------------------------------------------------------
// Lazy document (`DocOpen` + `DocMarkdown`) & HTML Page artifact cache
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum PageFetchStatus {
    Loading,
    Ready,
    NotFound,
    Error(String),
}

#[derive(Clone)]
struct PageCacheEntry {
    status: PageFetchStatus,
    title: Option<String>,
    is_board: bool,
    markdown: String,
    snapshot: Option<Pixels>,
    snap_started: bool,
}

thread_local! {
    static PAGE_CACHE: RefCell<BTreeMap<String, PageCacheEntry>> = const { RefCell::new(BTreeMap::new()) };
}

fn cache_snapshot(doc_id: &str) -> Option<PageCacheEntry> {
    PAGE_CACHE.with(|c| c.borrow().get(doc_id).cloned())
}

fn set_cache_entry(doc_id: String, entry: PageCacheEntry) {
    PAGE_CACHE.with(|c| {
        c.borrow_mut().insert(doc_id, entry);
    });
}

/// Invalidate cached preview for a linked document (e.g. on refresh or external edit).
pub fn invalidate_doc(doc_id: &str) {
    PAGE_CACHE.with(|c| {
        c.borrow_mut().remove(doc_id);
    });
}

fn decode_attachment_utf8(b64: &str) -> Option<String> {
    let trimmed = b64.trim();
    let payload = if let Some(after) = trimmed.strip_prefix("data:") {
        after.split_once(',').map(|(_, p)| p.trim()).unwrap_or(trimmed)
    } else {
        trimmed
    };
    let clean: String = if payload.contains(['\n', '\r', ' ']) {
        payload.chars().filter(|c| !c.is_whitespace()).collect()
    } else {
        payload.to_owned()
    };
    let bytes = B64.decode(clean.as_bytes()).ok()?;
    String::from_utf8(bytes).ok()
}

fn maybe_trigger_html_snapshot(cache_key: &str, html: &str, card_w: f64, card_h: f64) {
    if rune::is_headless() || html.trim().is_empty() {
        return;
    }
    let should_start = PAGE_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        let entry = map.entry(cache_key.to_owned()).or_insert(PageCacheEntry {
            status: PageFetchStatus::Ready,
            title: None,
            is_board: false,
            markdown: html.to_owned(),
            snapshot: None,
            snap_started: false,
        });
        if entry.snap_started || entry.snapshot.is_some() {
            false
        } else {
            entry.snap_started = true;
            true
        }
    });
    if !should_start {
        return;
    }

    let body_w = (card_w as f32).max(200.0);
    let body_h = (card_h as f32 - CARD_HEADER).max(200.0);
    let aspect = (body_w / body_h).clamp(0.25, 4.0);
    let view_w = body_w.clamp(390.0, 960.0);
    let view_h = (view_w / aspect).clamp(320.0, 1400.0);

    let spec = WebSpec {
        key: format!("wb-page-snap-{cache_key}"),
        source: WebSource::Html {
            html: html.to_owned(),
            base_url: None,
        },
        height: WebHeight::Fixed(view_h),
        themed: true,
        sandbox: WebSandbox::Artifact,
        transparent: false,
    };
    let key_owned = cache_key.to_owned();
    web_snapshot(&spec, view_w, 1.0, move |res| {
        if let Ok(png_bytes) = res
            && let Ok((w, h, rgba)) =
                rune::raster_rgba_contain(&png_bytes, 1600, 1600, ImageLimits::new())
            && let Some(handle) = crate::bg::handle()
        {
            handle.update(move |_st, tx| {
                PAGE_CACHE.with(|c| {
                    if let Some(entry) = c.borrow_mut().get_mut(&key_owned) {
                        entry.snapshot = Some(Pixels::from_rgba(w, h, rgba));
                    }
                });
                tx.instant();
            });
        }
    });
}

fn ensure_html_artifact_loaded(s: &State, cache_key: &str, card_w: f64, card_h: f64) {
    if cache_key.is_empty() || rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let already_started = PAGE_CACHE.with(|c| c.borrow().contains_key(cache_key));
    if already_started {
        return;
    }

    set_cache_entry(
        cache_key.to_owned(),
        PageCacheEntry {
            status: PageFetchStatus::Loading,
            title: None,
            is_board: false,
            markdown: String::new(),
            snapshot: None,
            snap_started: false,
        },
    );

    let (session_opt, call_id) = match cache_key.split_once(':') {
        Some((sess, cid)) if !sess.is_empty() && !cid.is_empty() => {
            (Some(sess.to_owned()), cid.to_owned())
        }
        _ => (None, cache_key.to_owned()),
    };

    let key_cb = cache_key.to_owned();
    let sess_fallback = session_opt.clone();
    let cid_fallback = call_id.clone();

    let fetch_att = move |st: &mut State,
                          path: String,
                          sess: String,
                          title: Option<String>,
                          key_att: String| {
        st.rpc.call::<methods::GetAttachment>(
            (path, Some(sess)),
            move |_st2, res2, tx2| {
                let mut html_for_snap: Option<String> = None;
                PAGE_CACHE.with(|c| {
                    let mut map = c.borrow_mut();
                    let entry = map.entry(key_att.clone()).or_insert(PageCacheEntry {
                        status: PageFetchStatus::Loading,
                        title: None,
                        is_board: false,
                        markdown: String::new(),
                        snapshot: None,
                        snap_started: false,
                    });
                    if title.is_some() {
                        entry.title = title;
                    }
                    match res2 {
                        Ok(b64) => {
                            if let Some(html) = decode_attachment_utf8(&b64) {
                                entry.markdown = html.clone();
                                entry.status = PageFetchStatus::Ready;
                                html_for_snap = Some(html);
                            } else {
                                entry.status =
                                    PageFetchStatus::Error("Could not decode page HTML".to_owned());
                            }
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            entry.status = if msg.to_ascii_lowercase().contains("not found") {
                                PageFetchStatus::NotFound
                            } else {
                                PageFetchStatus::Error(msg)
                            };
                        }
                    }
                });
                if let Some(html) = html_for_snap {
                    maybe_trigger_html_snapshot(&key_att, &html, card_w, card_h);
                }
                tx2.instant();
            },
        );
    };

    let fetch_att_fb = fetch_att.clone();
    s.rpc.call::<methods::GetArtifact>(
        (call_id, session_opt),
        move |st, res, tx| match res {
            Ok(art) => {
                let title = (!art.title.trim().is_empty()).then_some(art.title);
                fetch_att(st, art.path, art.session, title, key_cb);
            }
            Err(_) if sess_fallback.is_some() => {
                let key_list = key_cb.clone();
                let cid_target = cid_fallback.clone();
                st.rpc.call::<methods::ListArtifacts>(
                    (sess_fallback.clone(), None, None, None, None),
                    move |st2, res_list, tx2| {
                        match res_list {
                            Ok(arts) => {
                                if let Some(art) = arts.into_iter().find(|a| a.call_id == cid_target)
                                {
                                    let title = (!art.title.trim().is_empty()).then_some(art.title);
                                    fetch_att_fb(st2, art.path, art.session, title, key_list);
                                } else {
                                    PAGE_CACHE.with(|c| {
                                        if let Some(e) = c.borrow_mut().get_mut(&key_list) {
                                            e.status = PageFetchStatus::NotFound;
                                        }
                                    });
                                    tx2.instant();
                                }
                            }
                            Err(err) => {
                                PAGE_CACHE.with(|c| {
                                    if let Some(e) = c.borrow_mut().get_mut(&key_list) {
                                        e.status = PageFetchStatus::Error(err.to_string());
                                    }
                                });
                                tx2.instant();
                            }
                        }
                    },
                );
            }
            Err(err) => {
                let msg = err.to_string();
                let missing = msg.to_ascii_lowercase().contains("not found")
                    || msg.to_ascii_lowercase().contains("missing");
                PAGE_CACHE.with(|c| {
                    if let Some(e) = c.borrow_mut().get_mut(&key_cb) {
                        e.status = if missing {
                            PageFetchStatus::NotFound
                        } else {
                            PageFetchStatus::Error(msg)
                        };
                    }
                });
                tx.instant();
            }
        },
    );
}

fn ensure_page_loaded(s: &State, linked_doc_id: &str) {
    if linked_doc_id.is_empty() || rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let already_started = PAGE_CACHE.with(|c| c.borrow().contains_key(linked_doc_id));
    if already_started {
        return;
    }

    set_cache_entry(
        linked_doc_id.to_string(),
        PageCacheEntry {
            status: PageFetchStatus::Loading,
            title: None,
            is_board: false,
            markdown: String::new(),
            snapshot: None,
            snap_started: false,
        },
    );

    let rpc_open = s.rpc.clone();
    let rpc_md = s.rpc.clone();
    let id_for_open = linked_doc_id.to_string();
    let id_for_md = linked_doc_id.to_string();

    // Fetch metadata via `DocOpen` (confirms existence, title, and Note vs Board kind).
    rpc_open.call::<methods::DocOpen>((id_for_open.clone(), None), move |_st, res, tx| {
        match res {
            Ok(opened) => {
                let title = (!opened.meta.title.trim().is_empty()).then(|| opened.meta.title);
                let is_board = matches!(opened.meta.kind, DocKind::Board);
                PAGE_CACHE.with(|c| {
                    let mut map = c.borrow_mut();
                    let entry = map.entry(id_for_open.clone()).or_insert(PageCacheEntry {
                        status: PageFetchStatus::Loading,
                        title: None,
                        is_board: false,
                        markdown: String::new(),
                        snapshot: None,
                        snap_started: false,
                    });
                    if title.is_some() {
                        entry.title = title;
                    }
                    entry.is_board = is_board;
                });
            }
            Err(err) => {
                let msg = err.to_string();
                let missing = msg.to_ascii_lowercase().contains("not found")
                    || msg.to_ascii_lowercase().contains("missing")
                    || msg.to_ascii_lowercase().contains("deleted");
                PAGE_CACHE.with(|c| {
                    let mut map = c.borrow_mut();
                    let entry = map.entry(id_for_open.clone()).or_insert(PageCacheEntry {
                        status: PageFetchStatus::Loading,
                        title: None,
                        is_board: false,
                        markdown: String::new(),
                        snapshot: None,
                        snap_started: false,
                    });
                    if entry.markdown.is_empty() {
                        entry.status = if missing {
                            PageFetchStatus::NotFound
                        } else {
                            PageFetchStatus::Error(msg)
                        };
                    }
                });
            }
        }
        tx.instant();
    });

    // Fetch markdown preview via `DocMarkdown`.
    rpc_md.call::<methods::DocMarkdown>((id_for_md.clone(),), move |_st, res, tx| {
        PAGE_CACHE.with(|c| {
            let mut map = c.borrow_mut();
            let entry = map.entry(id_for_md.clone()).or_insert(PageCacheEntry {
                status: PageFetchStatus::Loading,
                title: None,
                is_board: false,
                markdown: String::new(),
                snapshot: None,
                snap_started: false,
            });
            match res {
                Ok(md) => {
                    entry.markdown = md;
                    entry.status = PageFetchStatus::Ready;
                }
                Err(err) => {
                    if !matches!(entry.status, PageFetchStatus::NotFound) {
                        let msg = err.to_string();
                        if msg.to_ascii_lowercase().contains("not found") {
                            entry.status = PageFetchStatus::NotFound;
                        } else {
                            entry.status = PageFetchStatus::Error(msg);
                        }
                    }
                }
            }
        });
        tx.instant();
    });
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn linked_doc_id(card: &Card) -> &str {
    match &card.kind {
        CardKind::Page { doc_id } | CardKind::Note { doc_id } => doc_id.as_str(),
        _ => "",
    }
}

fn is_html_page_card(card: &Card) -> bool {
    matches!(&card.kind, CardKind::Page { .. })
}

fn looks_like_html(src: &str) -> bool {
    let trimmed = src.trim_start();
    trimmed.len() >= 6
        && (trimmed
            .get(..14)
            .is_some_and(|p| p.eq_ignore_ascii_case("<!doctype html"))
            || trimmed
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("<html")))
}

fn strip_markdown_excerpt(md: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(md.len()));
    for line in md.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("```") {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '>'])
            .trim();
        if cleaned.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(cleaned);
        if out.chars().count() >= max_chars {
            break;
        }
    }
    if out.chars().count() > max_chars {
        let truncated: String = out.chars().take(max_chars).collect();
        format!("{truncated}…")
    } else {
        out
    }
}

fn truncate_markdown_for_card(md: &str, max_chars: usize) -> String {
    if md.chars().count() <= max_chars {
        return md.to_string();
    }
    let mut cut: String = md.chars().take(max_chars).collect();
    if let Some(pos) = cut.rfind('\n')
        && pos > max_chars / 2
    {
        cut.truncate(pos);
    }
    cut.push_str("\n\n…");
    cut
}

fn accent_for(colour: Option<FrameColour>, t: &Tok) -> rune::Color {
    match colour {
        Some(FrameColour::Blue) => t.wb_blue,
        Some(FrameColour::Green) => t.wb_green,
        Some(FrameColour::Amber) => t.wb_amber,
        Some(FrameColour::Red) => t.wb_red,
        Some(FrameColour::Violet) => t.wb_violet,
        Some(FrameColour::Neutral) | None => t.wb_blue,
    }
}

struct ResolvedPage {
    doc_id: String,
    cache_key: String,
    title: String,
    is_board: bool,
    is_html_page: bool,
    body: String,
    snapshot: Option<Pixels>,
    status: PageFetchStatus,
}

fn resolve_page(s: &State, card: &Card) -> ResolvedPage {
    let doc_id = linked_doc_id(card).to_string();
    let is_html_page = is_html_page_card(card);
    let cache_key = if !doc_id.is_empty() {
        doc_id.clone()
    } else if looks_like_html(&card.body) {
        format!("inline-{}", card.id)
    } else {
        String::new()
    };
    let cached = (!cache_key.is_empty())
        .then(|| cache_snapshot(&cache_key))
        .flatten();

    let channel_meta = (!is_html_page)
        .then(|| {
            s.doc_sync
                .channels
                .get(&doc_id)
                .and_then(|ch| ch.meta.as_ref())
        })
        .flatten();

    let library_doc = (!is_html_page)
        .then(|| s.sidebar.library.docs.iter().find(|d| d.id == doc_id))
        .flatten();

    let is_board = !is_html_page
        && (library_doc.is_some_and(|d| matches!(d.kind, DocKind::Board))
            || channel_meta.is_some_and(|m| m.kind.eq_ignore_ascii_case("board"))
            || cached.as_ref().is_some_and(|c| c.is_board));

    let fallback_title = if is_html_page {
        "HTML Page"
    } else if is_board {
        "Untitled board"
    } else {
        "Untitled note"
    };

    let title = if !card.title.trim().is_empty() {
        card.title.trim().to_string()
    } else if let Some(t) = channel_meta
        .map(|m| m.title.trim())
        .filter(|t| !t.is_empty())
    {
        t.to_string()
    } else if let Some(t) = library_doc
        .map(|d| d.title.trim())
        .filter(|t| !t.is_empty())
    {
        t.to_string()
    } else if let Some(t) = cached
        .as_ref()
        .and_then(|c| c.title.as_deref())
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        t.to_string()
    } else {
        fallback_title.to_string()
    };

    let snapshot = cached.as_ref().and_then(|c| c.snapshot.clone());

    let (body, status) = if let Some(ref c) = cached {
        if !c.markdown.trim().is_empty() {
            (c.markdown.clone(), PageFetchStatus::Ready)
        } else if !card.body.trim().is_empty() {
            (card.body.clone(), PageFetchStatus::Ready)
        } else {
            (String::new(), c.status.clone())
        }
    } else if !card.body.trim().is_empty() {
        (card.body.clone(), PageFetchStatus::Ready)
    } else if doc_id.is_empty() {
        (String::new(), PageFetchStatus::NotFound)
    } else if rune::is_headless() || s.conn != ConnState::Open {
        (String::new(), PageFetchStatus::Ready)
    } else {
        (String::new(), PageFetchStatus::Loading)
    };

    ResolvedPage {
        doc_id,
        cache_key,
        title,
        is_board,
        is_html_page,
        body,
        snapshot,
        status,
    }
}

fn render_html_page_body(
    cx: &mut Cx<State>,
    t: &Tok,
    card: &Card,
    resolved: &ResolvedPage,
    lod: LodLevel,
) -> El {
    // 1. Live interactive WKWebView when actively editing the HTML page card at Full LOD.
    if card.state == CardState::Editing && lod == LodLevel::Full && looks_like_html(&resolved.body)
    {
        let body_h = (card.h as f32 - CARD_HEADER).max(120.0);
        let spec = WebSpec {
            key: format!("wb-page-{}-{}", resolved.cache_key, card.id),
            source: WebSource::Html {
                html: resolved.body.clone(),
                base_url: None,
            },
            sandbox: WebSandbox::Artifact,
            height: WebHeight::Fixed(body_h),
            themed: true,
            transparent: false,
        };
        return col()
            .w_full()
            .h_full()
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(web_view(&spec, cx, |_: &mut State, ev, tx| {
                if let crate::web::WebEvent::LinkClicked(url) = ev {
                    let _ = tx.open_url(&url);
                }
            }));
    }

    // 2. Crisp offscreen HTML snapshot available -> full-bleed top-aligned viewport preview.
    if let Some(ref px) = resolved.snapshot {
        return col()
            .w_full()
            .h_full()
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(
                el().key(format!("wb-page-snap:{}", card.id))
                    .w_full()
                    .grow(1.0)
                    .min_w(0.0)
                    .min_h(0.0)
                    .clip_soft(0.0)
                    .pixels_fit(px, SurfaceFit::Fill)
                    .surface_anchor(Align::Center, Align::Start),
            );
    }

    // 3. Missing artifact or fetch error.
    if matches!(resolved.status, PageFetchStatus::NotFound) && resolved.body.trim().is_empty() {
        return col()
            .w_full()
            .h_full()
            .fill(t.bg_layer_1)
            .items_center()
            .justify_center()
            .padding(12.0)
            .clip_soft(0.0)
            .child(
                row()
                    .px(10.0)
                    .py(6.0)
                    .gap(6.0)
                    .items_center()
                    .radius(8.0)
                    .fill(t.status_danger_bg)
                    .border(1.0, t.status_danger_border)
                    .child(icons::alert_circle(13.0, t.status_danger_fg))
                    .child(
                        text("source gone")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.status_danger_fg),
                    ),
            );
    }
    if let PageFetchStatus::Error(ref msg) = resolved.status
        && resolved.body.trim().is_empty()
    {
        return col()
            .w_full()
            .h_full()
            .fill(t.bg_layer_1)
            .items_center()
            .justify_center()
            .padding(12.0)
            .clip_soft(0.0)
            .child(
                row()
                    .px(10.0)
                    .py(6.0)
                    .gap(6.0)
                    .items_center()
                    .radius(8.0)
                    .fill(t.status_warning_bg)
                    .border(1.0, t.status_warning_border)
                    .child(icons::alert_circle(13.0, t.status_warning_fg))
                    .child(
                        text(msg)
                            .font(text_xs(weight::MEDIUM))
                            .color(t.status_warning_fg)
                            .max_lines(2)
                            .wrap(),
                    ),
            );
    }

    // 4. HTML loading or offscreen web_snapshot in flight -> clean page skeleton (never "Empty note").
    col()
        .w_full()
        .h_full()
        .fill(t.bg_layer_1)
        .padding(14.0)
        .gap(10.0)
        .clip_soft(0.0)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .child(icons::globe(13.0, t.fg_tertiary))
                .child(
                    text(&resolved.title)
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    el().px(5.0)
                        .py(1.0)
                        .radius(4.0)
                        .fill(t.bg_layer_2)
                        .child(
                            text("Page")
                                .font(text_px(10.0, 14.0, weight::MEDIUM))
                                .color(t.fg_tertiary),
                        ),
                ),
        )
        .child(el().w_frac(0.68).h(12.0).radius(4.0).fill(t.bg_layer_3))
        .child(el().w_full().h(56.0).radius(6.0).fill(t.bg_layer_2))
        .child(el().w_frac(0.84).h(10.0).radius(4.0).fill(t.bg_layer_2))
        .child(el().w_frac(0.56).h(10.0).radius(4.0).fill(t.bg_layer_2))
}

// ---------------------------------------------------------------------------
// Frozen seam renderer
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, card: &Card, lod: LodLevel) -> El {
    let t = tok(cx);
    let accent = accent_for(card.colour, t);
    let resolved = resolve_page(s, card);

    // 1. Schematic LOD: ultra-cheap colour block + icon + single truncated title (zero Markdown / WebView).
    if lod == LodLevel::Schematic {
        let icon = if resolved.is_html_page {
            icons::globe(15.0, accent)
        } else if resolved.is_board {
            icons::book_open(15.0, accent)
        } else {
            icons::file_text(15.0, accent)
        };
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .gap(6.0)
            .justify_center()
            .fill(accent.alpha(0.08))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icon)
                    .child(
                        text(&resolved.title)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    // Trigger lazy RPC hydration in live sessions for Compact/Full LODs.
    if resolved.is_html_page {
        if !resolved.doc_id.is_empty() {
            ensure_html_artifact_loaded(s, &resolved.doc_id, card.w, card.h);
        } else if looks_like_html(&resolved.body) && !resolved.cache_key.is_empty() {
            maybe_trigger_html_snapshot(&resolved.cache_key, &resolved.body, card.w, card.h);
        }
        return render_html_page_body(cx, t, card, &resolved, lod);
    }

    if !resolved.doc_id.is_empty() {
        ensure_page_loaded(s, &resolved.doc_id);
    }
    if looks_like_html(&resolved.body) && !resolved.cache_key.is_empty() {
        maybe_trigger_html_snapshot(&resolved.cache_key, &resolved.body, card.w, card.h);
        return render_html_page_body(cx, t, card, &resolved, lod);
    }

    // 2. Compact LOD for linked Note/Board: compact header + 4-line plain-text excerpt.
    if lod == LodLevel::Compact {
        let icon = if resolved.is_board {
            icons::book_open(13.0, accent)
        } else {
            icons::file_text(13.0, accent)
        };
        let badge_label = if resolved.is_board { "Board" } else { "Note" };
        let snippet = strip_markdown_excerpt(&resolved.body, 220);

        let mut body = col()
            .w_full()
            .h_full()
            .padding(10.0)
            .gap(6.0)
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icon)
                    .child(
                        text(&resolved.title)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        el().px(5.0)
                            .py(1.0)
                            .radius(4.0)
                            .fill(accent.alpha(0.12))
                            .child(
                                text(badge_label)
                                    .font(text_px(10.0, 14.0, weight::MEDIUM))
                                    .color(accent),
                            ),
                    ),
            );

        body = match &resolved.status {
            PageFetchStatus::NotFound if snippet.is_empty() => body.child(
                text("Source gone")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.status_danger_fg),
            ),
            PageFetchStatus::Loading if snippet.is_empty() => body.child(
                text("Loading note…")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
            _ if snippet.is_empty() => body.child(
                text("Empty note")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
            _ => body.child(
                text(&snippet)
                    .font(text_px(11.5, 16.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap()
                    .max_lines(4),
            ),
        };
        return body;
    }

    // 3. Full LOD for linked Note/Board: clean Markdown preview body.
    let content = match &resolved.status {
        PageFetchStatus::NotFound if resolved.body.trim().is_empty() => col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .items_center()
            .justify_center()
            .gap(6.0)
            .padding(14.0)
            .child(
                row()
                    .px(10.0)
                    .py(6.0)
                    .gap(6.0)
                    .items_center()
                    .radius(8.0)
                    .fill(t.status_danger_bg)
                    .border(1.0, t.status_danger_border)
                    .child(icons::alert_circle(14.0, t.status_danger_fg))
                    .child(
                        text("source gone")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.status_danger_fg),
                    ),
            ),
        PageFetchStatus::Error(msg) if resolved.body.trim().is_empty() => col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .items_center()
            .justify_center()
            .gap(6.0)
            .padding(14.0)
            .child(
                row()
                    .px(10.0)
                    .py(6.0)
                    .gap(6.0)
                    .items_center()
                    .radius(8.0)
                    .fill(t.status_warning_bg)
                    .border(1.0, t.status_warning_border)
                    .child(icons::alert_circle(14.0, t.status_warning_fg))
                    .child(
                        text(msg)
                            .font(text_xs(weight::MEDIUM))
                            .color(t.status_warning_fg)
                            .max_lines(2)
                            .wrap(),
                    ),
            ),
        PageFetchStatus::Loading if resolved.body.trim().is_empty() => col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(12.0)
            .gap(8.0)
            .child(el().w_frac(0.72).h(12.0).radius(4.0).fill(t.bg_layer_3))
            .child(el().w_full().h(10.0).radius(4.0).fill(t.bg_layer_2))
            .child(el().w_frac(0.86).h(10.0).radius(4.0).fill(t.bg_layer_2))
            .child(el().w_frac(0.55).h(10.0).radius(4.0).fill(t.bg_layer_2)),
        _ if resolved.body.trim().is_empty() => {
            let empty_label = if resolved.is_board {
                "Empty board"
            } else {
                "Empty note"
            };
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .justify_center()
                .padding(14.0)
                .child(
                    text(empty_label)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                )
        }
        _ => {
            let excerpt = truncate_markdown_for_card(&resolved.body, 2400);
            let kit = theme_kit::kit(cx);
            let mut body = col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(12.0)
                .child(Markdown::new(&excerpt).build(&kit));
            if card.state == CardState::Editing {
                body = body.scroll(ScrollSpec::default());
            }
            body
        }
    };

    col()
        .w_full()
        .h_full()
        .fill(t.bg_layer_1)
        .clip_soft(0.0)
        .child(content)
}
