//! Linked Note/Board & HTML Page preview card body.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/cards/PageCard.tsx`
//! and linked Note/Board excerpt preview behavior.
//!
//! Owned by lane `whiteboard-cards`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::Markdown;

use crate::app::{Route, State};
use crate::icons;
use crate::panes::tiles::open::{open_note_tile, talk_pane_to_keep};
use crate::rpc::ConnState;
use crate::theme::{Tok, text_px, text_xs, tok, weight};
use crate::theme_kit;
use crate::web::{WebHeight, WebSandbox, WebSource, WebSpec, web_view};
use crate::whiteboard::lod::LodLevel;
use crate::whiteboard::model::{Card, CardKind, FrameColour};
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
// Lazy document preview cache (`DocOpen` + `DocMarkdown`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum PageFetchStatus {
    Loading,
    Ready,
    NotFound,
    Error(String),
}

#[derive(Clone, Debug)]
struct PageCacheEntry {
    status: PageFetchStatus,
    title: Option<String>,
    is_board: bool,
    markdown: String,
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
        CardKind::Page { doc_id } => doc_id.as_str(),
        _ => "",
    }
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

fn resolve_open_host_session(s: &State) -> String {
    talk_pane_to_keep(s)
        .or_else(|| s.panes.focused.clone())
        .or_else(|| s.panes.first.clone())
        .unwrap_or_default()
}

fn open_linked_note(s: &mut State, doc_id: &str, title: &str, tx: &mut Tx) {
    if doc_id.is_empty() {
        return;
    }
    let host_session = resolve_open_host_session(s);
    open_note_tile(s, &host_session, doc_id, Some(title), None, tx);
    if matches!(s.route, Route::NewChat | Route::View(_)) && !s.panes.leaves.is_empty() {
        s.route = Route::Session(host_session);
    }
    tx.instant();
}

struct ResolvedPage {
    doc_id: String,
    title: String,
    is_board: bool,
    body: String,
    status: PageFetchStatus,
}

fn resolve_page(s: &State, card: &Card) -> ResolvedPage {
    let doc_id = linked_doc_id(card).to_string();
    let cached = (!doc_id.is_empty()).then(|| cache_snapshot(&doc_id)).flatten();

    let channel_meta = s
        .doc_sync
        .channels
        .get(&doc_id)
        .and_then(|ch| ch.meta.as_ref());

    let library_doc = s.sidebar.library.docs.iter().find(|d| d.id == doc_id);

    let is_board = library_doc.is_some_and(|d| matches!(d.kind, DocKind::Board))
        || channel_meta.is_some_and(|m| m.kind.eq_ignore_ascii_case("board"))
        || cached.as_ref().is_some_and(|c| c.is_board);

    let fallback_title = if is_board {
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
        title,
        is_board,
        body,
        status,
    }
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
        let icon = if resolved.is_board {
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
                        text(&resolved.title).font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    // Trigger lazy RPC hydration in live sessions for Compact/Full LODs.
    if !resolved.doc_id.is_empty() {
        ensure_page_loaded(s, &resolved.doc_id);
    }

    // 2. Compact LOD: compact header + 4-line plain-text excerpt (zero Markdown / WebView).
    if lod == LodLevel::Compact {
        let icon = if resolved.is_board {
            icons::book_open(13.0, accent)
        } else {
            icons::file_text(13.0, accent)
        };
        let badge_label = if resolved.is_board { "Board" } else { "Note" };
        let snippet = if looks_like_html(&resolved.body) {
            "HTML page preview".to_string()
        } else {
            strip_markdown_excerpt(&resolved.body, 220)
        };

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
                        text(&resolved.title).font(text_xs(weight::SEMIBOLD))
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
                                text(badge_label).font(text_px(10.0, 14.0, weight::MEDIUM))
                                    .color(accent),
                            ),
                    ),
            );

        body = match &resolved.status {
            PageFetchStatus::NotFound if snippet.is_empty() => body.child(
                text("Source gone").font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.status_danger_fg),
            ),
            PageFetchStatus::Loading if snippet.is_empty() => body.child(
                text("Loading note…").font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
            _ if snippet.is_empty() => body.child(
                text("Empty note").font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
            _ => body.child(
                text(&snippet).font(text_px(11.5, 16.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap()
                    .max_lines(4),
            ),
        };
        return body;
    }

    // 3. Full LOD: interactive header bar + "Open note" button + Markdown / HTML preview body.
    let icon = if resolved.is_board {
        icons::book_open(13.0, accent)
    } else {
        icons::file_text(13.0, accent)
    };
    let open_label = if resolved.is_board {
        "Open board"
    } else {
        "Open note"
    };
    let open_doc_id = resolved.doc_id.clone();
    let open_title = resolved.title.clone();
    let can_open = !open_doc_id.is_empty() && !matches!(resolved.status, PageFetchStatus::NotFound);

    let mut header = row()
        .w_full()
        .h(32.0)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icon)
        .child(
            text(&resolved.title).font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if resolved.is_board {
        header = header.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(accent.alpha(0.12))
                .child(text("Board").font(text_px(10.0, 14.0, weight::MEDIUM)).color(accent)),
        );
    }

    if can_open {
        let btn_key = format!("wb-page-open-{}", card.id);
        header = header.child(
            row()
                .key(btn_key)
                .px(6.0)
                .py(3.0)
                .gap(4.0)
                .items_center()
                .radius(5.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .hover_fill(t.bg_layer_3)
                .cursor(Cursor::Pointer)
                .label(open_label)
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    open_linked_note(st, &open_doc_id, &open_title, tx);
                })
                .child(icons::panel_right(11.0, t.fg_secondary))
                .child(
                    text(open_label).font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    }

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
                        text("source gone").font(text_xs(weight::MEDIUM)).color(t.status_danger_fg),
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
                        text(msg).font(text_xs(weight::MEDIUM))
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
                "Empty board — open in pane to add sections"
            } else {
                "Empty note — open in pane to start writing"
            };
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .justify_center()
                .padding(14.0)
                .child(
                    text(empty_label).font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                )
        }
        _ if looks_like_html(&resolved.body) => {
            let body_h = (card.h as f32 - 32.0).max(120.0);
            let spec = WebSpec {
                key: format!("wb-page-{}-{}", resolved.doc_id, card.id),
                source: WebSource::Html {
                    html: resolved.body.clone(),
                    base_url: None,
                },
                sandbox: WebSandbox::Artifact,
                height: WebHeight::Fixed(body_h),
                themed: true,
                transparent: false,
            };
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .clip_soft(0.0)
                .child(web_view(&spec, cx, |_: &mut State, ev, tx| {
                    if let crate::web::WebEvent::LinkClicked(url) = ev {
                        let _ = tx.open_url(&url);
                    }
                }))
        }
        _ => {
            let excerpt = truncate_markdown_for_card(&resolved.body, 2400);
            let kit = theme_kit::kit(cx);
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(12.0)
                .scroll(ScrollSpec::default())
                .child(Markdown::new(&excerpt).build(&kit))
        }
    };

    col()
        .w_full()
        .h_full()
        .fill(t.bg_layer_1)
        .clip_soft(0.0)
        .child(header)
        .child(content)
}
