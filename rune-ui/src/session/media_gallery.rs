//! ImageGalleryLightbox (responsive thumbnail grid, filmstrip, keyboard nav, zoom/pan, fullscreen lightbox modal).
//! Lane: `session-media`.
//! React source:
//! - `crates/desktop/ui/src/components/media/image/ImageGalleryLightbox.tsx`
//! - `crates/desktop/ui/src/components/media/image/lightboxSafeArea.ts`

#![allow(dead_code, unused_variables)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use rune::{
    Color, Cursor, Cx, Drag, El, EscapeBand, Key, KeyEvent, Phase, Tx, WheelEvent, col, el, row,
    spacer, text,
};
use rune_kit::media_viewer::{MediaRect, ViewerCamera, pan_camera_by, zoom_camera_at};

use crate::app::State;
use crate::icons;
use crate::session::{CardCtx, Entry, media_annotations, media_image};
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{OVERLAY_MODALS, overlay_fade_transition, scrim_color};

// ---------------------------------------------------------------------------
// Frozen seam type: `LightboxState`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LightboxState {
    pub open: bool,
    pub active_index: usize,
    pub items: Vec<String>,
}

// ---------------------------------------------------------------------------
// Per-gallery transient viewer state (zoom/pan inside lightbox + active inline slide)
// ---------------------------------------------------------------------------

const MIN_ZOOM: f32 = 1.0;
const MAX_ZOOM: f32 = 8.0;
/// Top clearance matching `lightboxSafeArea.ts` (`macOS` overlay titlebar inset).
const LIGHTBOX_SAFE_TOP: f32 = 38.0;

#[derive(Clone, Debug)]
struct GalleryLocalState {
    inline_index: usize,
    lightbox_camera: ViewerCamera,
    one_to_one: bool,
    copied: bool,
}

impl Default for GalleryLocalState {
    fn default() -> Self {
        Self {
            inline_index: 0,
            lightbox_camera: ViewerCamera::default(),
            one_to_one: false,
            copied: false,
        }
    }
}

thread_local! {
    static GALLERY_STORE: RefCell<BTreeMap<String, GalleryLocalState>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn with_gallery_mut<R>(key: &str, f: impl FnOnce(&mut GalleryLocalState) -> R) -> R {
    GALLERY_STORE.with(|store| {
        let mut map = store.borrow_mut();
        let st = map.entry(key.to_owned()).or_default();
        f(st)
    })
}

fn snapshot_gallery(key: &str) -> GalleryLocalState {
    GALLERY_STORE.with(|store| store.borrow().get(key).cloned().unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Frozen seam: `media_gallery::view`
// ---------------------------------------------------------------------------

/// Renders `ImageGalleryLightbox`: header with counter (`2 / 6`), active preview stage,
/// responsive thumbnail grid, annotation toolbar/notes, and portaled fullscreen lightbox modal.
///
/// Frozen seam signature from `CONTRACT.md` / `src/session/media_gallery.rs`.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = tok(cx);
    let spec = media_image::extract_image_media_spec(entry);
    let key = format!("media-gal:{}:{}", ctx.pane_leaf, spec.card_id);
    let lightbox_key = resolve_lightbox_key(s, &spec.card_id);

    media_annotations::seed_notes_once(&key, spec.initial_notes.clone(), spec.initial_annotating);
    media_annotations::maybe_fetch_notes_rpc(s, &key, &spec.card_id, ctx.session_id);

    // Ensure at least one item list (or render clean empty state if empty).
    let items: Vec<media_image::ImageSlide> = if spec.gallery_items.is_empty() {
        Vec::new()
    } else {
        spec.gallery_items.clone()
    };
    let count = items.len();
    let local = snapshot_gallery(&key);
    let lb_state = s.session.media_lightboxes.get(&lightbox_key);
    let active_idx = if count == 0 {
        0
    } else if let Some(lb) = lb_state {
        lb.active_index.min(count - 1)
    } else {
        local.inline_index.min(count - 1)
    };

    let annotating = media_annotations::is_annotating(&key);
    let (note_count, agent_notes) = media_annotations::note_counts(&key);
    let is_agent_driven = spec.agent_notice.is_some() || agent_notes > 0;
    let item_paths: Vec<String> = items.iter().map(|i| i.path.clone()).collect();

    // ---- Header bar ----
    let counter_text = if count == 0 {
        "0 / 0".to_owned()
    } else {
        format!("{} / {}", active_idx + 1, count)
    };
    let active_title = items
        .get(active_idx)
        .map(|sl| sl.title.clone())
        .unwrap_or_else(|| spec.title.clone());

    let mut left = row().items_center().gap(6.0).grow(1.0).min_w(0.0);
    left = left.child(
        row()
            .items_center()
            .gap(4.0)
            .px(6.0)
            .py(2.0)
            .radius(5.0)
            .fill(t.bg_layer_2)
            .child(icons::images(12.0, t.fg_secondary))
            .child(
                text(counter_text.clone())
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_secondary),
            ),
    );
    left = left.child(
        text(active_title.clone())
            .font(text_xs(weight::MEDIUM))
            .color(t.fg_primary)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );

    // Header actions: Annotate, Open Lightbox, Open in pane
    let k_ann = key.clone();
    let ann_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/annotate"),
        "Annotate active slide",
        icons::message_square_plus(13.0, if annotating { t.fg_accent } else { t.fg_secondary }),
        annotating,
        count == 0,
        move |_s, tx| {
            media_annotations::toggle_annotating(&k_ann);
            tx.instant();
        },
    );

    let lb_open_key = lightbox_key.clone();
    let lb_open_paths = item_paths.clone();
    let k_open_reset = lightbox_key.clone();
    let expand_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/expand-lightbox"),
        "Open fullscreen lightbox",
        icons::expand(13.0, t.fg_secondary),
        false,
        count == 0,
        move |s, tx| {
            with_gallery_mut(&k_open_reset, |g| {
                g.lightbox_camera = ViewerCamera::default();
                g.one_to_one = false;
            });
            s.session.media_lightboxes.insert(
                lb_open_key.clone(),
                LightboxState {
                    open: true,
                    active_index: active_idx,
                    items: lb_open_paths.clone(),
                },
            );
            tx.instant();
        },
    );

    let open_session = ctx.session_id.to_owned();
    let open_leaf = ctx.pane_leaf.to_owned();
    let open_cid = spec.card_id.clone();
    let open_title = spec.title.clone();
    let open_path = items
        .get(active_idx)
        .map(|s| s.path.clone())
        .unwrap_or_default();
    let open_pane = media_image::chrome_icon_btn(
        t,
        format!("{key}/open-pane"),
        "Open gallery in pane",
        icons::app_window(13.0, t.fg_secondary),
        false,
        count == 0,
        move |s, tx| {
            let local_ctx = CardCtx {
                session_id: &open_session,
                pane_leaf: &open_leaf,
                read_only: false,
                compact: false,
                wide: false,
                pane_width: 0.0,
            };
            media_image::open_media_in_pane(
                s,
                &local_ctx,
                &open_cid,
                &open_title,
                &open_path,
                "gallery",
                tx,
            );
        },
    );

    let header = row()
        .key(format!("{key}/header"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .px(12.0)
        .py(6.0)
        .fill(t.bg_layer_2.alpha(0.45))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(left)
        .child(ann_btn)
        .child(expand_btn)
        .child(open_pane);

    // ---- Empty state ----
    if count == 0 {
        return col()
            .key(key)
            .w_full()
            .min_w(0.0)
            .radius(radius::LG)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .clip_soft(0.0)
            .child(header)
            .child(
                el().w_full()
                    .h(140.0)
                    .center()
                    .child(
                        col()
                            .items_center()
                            .gap(6.0)
                            .child(icons::images(22.0, t.fg_tertiary))
                            .child(
                                text("No images in gallery")
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.fg_tertiary),
                            ),
                    ),
            );
    }

    // ---- Active preview stage ----
    let active_slide = &items[active_idx];
    let stage_w = (ctx.pane_width - 48.0).clamp(280.0, 760.0);
    let stage_h = (stage_w * 0.56).clamp(200.0, 340.0);
    let active_surface = media_image::render_visual_surface(
        t,
        format!("{key}/preview-{active_idx}"),
        active_slide,
        ViewerCamera::default(),
        None,
        false,
    );

    let lb_stage_key = lightbox_key.clone();
    let lb_stage_paths = item_paths.clone();
    let mut preview = el()
        .key(format!("{key}/active-stage"))
        .w_full()
        .h(stage_h)
        .fill(t.bg_layer_2)
        .clip_soft(0.0)
        .child(active_surface);

    // Clicking the active preview opens the lightbox (when not annotating)
    if !annotating {
        preview = preview
            .cursor(Cursor::Pointer)
            .on_double_press(move |s: &mut State, tx: &mut Tx| {
                s.session.media_lightboxes.insert(
                    lb_stage_key.clone(),
                    LightboxState {
                        open: true,
                        active_index: active_idx,
                        items: lb_stage_paths.clone(),
                    },
                );
                tx.instant();
            });
    }

    // Inline prev / next quick-nav buttons when multiple images exist
    if count > 1 && !annotating {
        let prev_idx = if active_idx == 0 { count - 1 } else { active_idx - 1 };
        let next_idx = (active_idx + 1) % count;
        let k_prev = key.clone();
        let lb_prev = lightbox_key.clone();
        let paths_prev = item_paths.clone();
        let k_next = key.clone();
        let lb_next = lightbox_key.clone();
        let paths_next = item_paths.clone();

        let prev_btn = el()
            .key(format!("{key}/inline-prev"))
            .role("button")
            .label("Previous image")
            .pin(Some(10.0), Some((stage_h - 32.0) * 0.5), None, None)
            .size(32.0, 32.0)
            .center()
            .radius(radius::FULL)
            .fill(t.bg_page.alpha(0.75))
            .border(1.0, t.border_subtle)
            .hover_fill(t.bg_elevated)
            .press_fill(t.bg_layer_2)
            .paint_order(55)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                with_gallery_mut(&k_prev, |g| g.inline_index = prev_idx);
                if let Some(lb) = s.session.media_lightboxes.get_mut(&lb_prev) {
                    lb.active_index = prev_idx;
                } else {
                    s.session.media_lightboxes.insert(
                        lb_prev.clone(),
                        LightboxState {
                            open: false,
                            active_index: prev_idx,
                            items: paths_prev.clone(),
                        },
                    );
                }
                tx.instant();
            })
            .child(icons::chevron_left(16.0, t.fg_primary));

        let next_btn = el()
            .key(format!("{key}/inline-next"))
            .role("button")
            .label("Next image")
            .pin(None, Some((stage_h - 32.0) * 0.5), Some(10.0), None)
            .size(32.0, 32.0)
            .center()
            .radius(radius::FULL)
            .fill(t.bg_page.alpha(0.75))
            .border(1.0, t.border_subtle)
            .hover_fill(t.bg_elevated)
            .press_fill(t.bg_layer_2)
            .paint_order(55)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                with_gallery_mut(&k_next, |g| g.inline_index = next_idx);
                if let Some(lb) = s.session.media_lightboxes.get_mut(&lb_next) {
                    lb.active_index = next_idx;
                } else {
                    s.session.media_lightboxes.insert(
                        lb_next.clone(),
                        LightboxState {
                            open: false,
                            active_index: next_idx,
                            items: paths_next.clone(),
                        },
                    );
                }
                tx.instant();
            })
            .child(icons::chevron_right(16.0, t.fg_primary));

        preview = preview.child(prev_btn).child(next_btn);
    }

    if annotating || note_count > 0 {
        preview = preview.child(media_annotations::view_overlay(
            s,
            cx,
            &key,
            &spec.card_id,
            ctx.session_id,
            ViewerCamera::default(),
            ctx.read_only,
            None,
        ));
    }

    // ---- Responsive thumbnail grid ----
    let cols = if ctx.pane_width >= 640.0 {
        5.0
    } else if ctx.pane_width >= 440.0 {
        4.0
    } else {
        3.0
    };
    let grid_inner_w = (stage_w - 20.0).max(200.0);
    let gap = 8.0;
    let tile_w = ((grid_inner_w - gap * (cols - 1.0)) / cols).clamp(72.0, 140.0);
    let tile_h = (tile_w * 0.75).round(); // 4:3 aspect

    let mut thumb_grid = row()
        .key(format!("{key}/thumb-grid"))
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gap(gap)
        .px(10.0)
        .py(10.0)
        .fill(t.bg_layer_1)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

    for (idx, slide) in items.iter().enumerate() {
        let selected = idx == active_idx;
        let k_sel = key.clone();
        let lb_sel = lightbox_key.clone();
        let paths_sel = item_paths.clone();
        let lb_dbl = lightbox_key.clone();
        let paths_dbl = item_paths.clone();

        let thumb_art = media_image::render_visual_surface(
            t,
            format!("{key}/thumb-art-{idx}"),
            slide,
            ViewerCamera::default(),
            None,
            true,
        );

        let tile = el()
            .key(format!("{key}/thumb-{idx}"))
            .role("button")
            .label(format!("Image {} of {}: {}", idx + 1, count, slide.title))
            .help(slide.title.clone())
            .size(tile_w, tile_h)
            .radius(8.0)
            .fill(t.bg_layer_2)
            .border(
                if selected { 2.0 } else { 1.0 },
                if selected { t.fg_accent } else { t.border_subtle },
            )
            .clip_soft(0.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .focus_ring(2.0, 1.0, t.ring)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                with_gallery_mut(&k_sel, |g| g.inline_index = idx);
                s.session.media_lightboxes.insert(
                    lb_sel.clone(),
                    LightboxState {
                        open: false,
                        active_index: idx,
                        items: paths_sel.clone(),
                    },
                );
                tx.instant();
            })
            .on_double_press(move |s: &mut State, tx: &mut Tx| {
                s.session.media_lightboxes.insert(
                    lb_dbl.clone(),
                    LightboxState {
                        open: true,
                        active_index: idx,
                        items: paths_dbl.clone(),
                    },
                );
                tx.instant();
            })
            .child(thumb_art)
            .child(
                // Index badge top-left
                el().pin(Some(4.0), Some(4.0), None, None)
                    .px(5.0)
                    .py(1.0)
                    .radius(4.0)
                    .fill(if selected {
                        t.fg_accent
                    } else {
                        t.bg_page.alpha(0.75)
                    })
                    .paint_order(20)
                    .child(
                        text(format!("{}", idx + 1))
                            .font(text_px(10.0, 12.0, weight::SEMIBOLD))
                            .color(if selected {
                                t.fg_inverse
                            } else {
                                t.fg_primary
                            }),
                    ),
            )
            .child(
                // Bottom filename bar
                el().pin(Some(0.0), None, Some(0.0), Some(0.0))
                    .px(5.0)
                    .py(2.0)
                    .fill(t.bg_page.alpha(0.72))
                    .paint_order(20)
                    .child(
                        text(slide.title.clone())
                            .font(text_px(9.5, 12.0, weight::MEDIUM))
                            .color(t.fg_primary)
                            .min_w(0.0)
                            .truncate(),
                    ),
            );
        thumb_grid = thumb_grid.child(tile);
    }

    // ---- Assemble card + fullscreen lightbox portal ----
    let border_col = if is_agent_driven {
        t.share_amber.alpha(0.75)
    } else {
        t.border_subtle
    };

    let mut card = col()
        .key(key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, border_col)
        .clip_soft(0.0)
        .child(header);

    if annotating {
        card = card.child(media_annotations::view_toolbar(s, cx, &key));
    }

    card = card.child(preview).child(thumb_grid);

    if let Some(cap) = active_slide.caption.as_ref().or(spec.caption.as_ref()) {
        card = card.child(
            row()
                .key(format!("{key}/caption"))
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(7.0)
                .fill(t.bg_layer_1)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    text(cap.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    if let Some(notes_el) = media_annotations::view_notes_footer(
        s,
        cx,
        &key,
        &spec.card_id,
        ctx.session_id,
        &spec.title,
        "gallery",
        ctx.read_only,
        None,
    ) {
        card = card.child(notes_el);
    }

    // Fullscreen lightbox modal portal
    let lb_portal = view_lightbox_portal(s, cx, &lightbox_key, &spec.title, &items);
    card.child(lb_portal)
}

fn resolve_lightbox_key(s: &State, card_id: &str) -> String {
    if s.session.media_lightboxes.contains_key(card_id) {
        card_id.to_owned()
    } else {
        format!("lightbox:{card_id}")
    }
}

// ---------------------------------------------------------------------------
// Portaled Fullscreen Lightbox Modal (shared with `media_image.rs`)
// ---------------------------------------------------------------------------

/// Renders the fullscreen lightbox modal into `OVERLAY_MODALS` whenever
/// `s.session.media_lightboxes.get(lightbox_key)` has `open == true`.
pub(crate) fn view_lightbox_portal(
    s: &State,
    cx: &mut Cx<State>,
    lightbox_key: &str,
    fallback_title: &str,
    default_slides: &[media_image::ImageSlide],
) -> El {
    let host = el().key(format!("{lightbox_key}/host")).size(0.0, 0.0);
    let Some(lb) = s.session.media_lightboxes.get(lightbox_key) else {
        return host;
    };
    if !lb.open {
        return host;
    }

    let t = tok(cx);
    let (win_w, win_h) = cx.window_size();

    // Build slide list: prefer `default_slides` when matching count, otherwise construct from `lb.items`.
    let slides: Vec<media_image::ImageSlide> = if !lb.items.is_empty()
        && lb.items.len() != default_slides.len()
    {
        lb.items
            .iter()
            .enumerate()
            .map(|(idx, p)| media_image::ImageSlide {
                path: p.clone(),
                title: media_image::basename(p),
                caption: None,
                mime: Some("image/png".to_owned()),
                width: Some(1440),
                height: Some(960),
                bytes: None,
                artifact_id: None,
                variant: media_image::VisualVariant::Slide(idx),
            })
            .collect()
    } else if !default_slides.is_empty() {
        default_slides.to_vec()
    } else {
        vec![media_image::ImageSlide {
            path: fallback_title.to_owned(),
            title: fallback_title.to_owned(),
            caption: None,
            mime: Some("image/png".to_owned()),
            width: Some(1440),
            height: Some(960),
            bytes: None,
            artifact_id: None,
            variant: media_image::VisualVariant::Standard,
        }]
    };

    let count = slides.len().max(1);
    let active_idx = lb.active_index.min(count - 1);
    let slide = &slides[active_idx];
    let local = snapshot_gallery(lightbox_key);
    let zoom_pct = (local.lightbox_camera.zoom * 100.0).round() as u32;

    let stage_w = (win_w - 140.0).max(320.0);
    let stage_h = (win_h - LIGHTBOX_SAFE_TOP - 170.0).max(220.0);
    let stage_rect = MediaRect::new(0.0, 0.0, stage_w, stage_h);

    let close_key = lightbox_key.to_owned();
    let make_close = move || {
        let k = close_key.clone();
        move |s: &mut State, tx: &mut Tx| {
            if let Some(entry) = s.session.media_lightboxes.get_mut(&k) {
                entry.open = false;
            }
            with_gallery_mut(&k, |g| {
                g.lightbox_camera = ViewerCamera::default();
                g.one_to_one = false;
            });
            tx.instant();
        }
    };

    // ---- Top bar (with macOS safe area padding) ----
    let counter_pill = row()
        .key(format!("{lightbox_key}/counter"))
        .items_center()
        .gap(5.0)
        .px(10.0)
        .py(4.0)
        .radius(radius::FULL)
        .fill(t.bg_elevated)
        .border(1.0, t.border_subtle)
        .child(icons::images(13.0, t.fg_secondary))
        .child(
            text(format!("{} / {}", active_idx + 1, count))
                .font(text_xs_mono(weight::SEMIBOLD))
                .color(t.fg_primary),
        );

    let title_block = row()
        .items_center()
        .gap(8.0)
        .grow(1.0)
        .min_w(0.0)
        .child(
            text(slide.title.clone())
                .font(text_sm(weight::MEDIUM))
                .color(t.fg_primary)
                .min_w(0.0)
                .truncate(),
        );

    let k_zout = lightbox_key.to_owned();
    let zoom_out = media_image::chrome_icon_btn(
        t,
        format!("{lightbox_key}/lb-zoom-out"),
        "Zoom out (-)",
        icons::zoom_out(14.0, t.fg_primary),
        false,
        local.lightbox_camera.zoom <= MIN_ZOOM + 0.01,
        move |_s, tx| {
            with_gallery_mut(&k_zout, |g| {
                let next = (g.lightbox_camera.zoom / 1.25).max(MIN_ZOOM);
                g.lightbox_camera = zoom_camera_at(
                    g.lightbox_camera,
                    next,
                    stage_rect.center(),
                    stage_rect,
                    MIN_ZOOM,
                    MAX_ZOOM,
                );
                g.one_to_one = false;
            });
            tx.instant();
        },
    );

    let k_zreset = lightbox_key.to_owned();
    let zoom_reset = row()
        .key(format!("{lightbox_key}/lb-zoom-reset"))
        .role("button")
        .label("Reset zoom (0)")
        .items_center()
        .px(8.0)
        .h(26.0)
        .radius(6.0)
        .fill(t.bg_elevated)
        .border(1.0, t.border_subtle)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            with_gallery_mut(&k_zreset, |g| {
                g.lightbox_camera = ViewerCamera::default();
                g.one_to_one = false;
            });
            tx.instant();
        })
        .child(
            text(format!("{zoom_pct}%"))
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_primary),
        );

    let k_z11 = lightbox_key.to_owned();
    let zoom_1to1 = row()
        .key(format!("{lightbox_key}/lb-zoom-1to1"))
        .role("button")
        .label("Toggle 1:1 size")
        .items_center()
        .px(7.0)
        .h(26.0)
        .radius(6.0)
        .fill(if local.one_to_one {
            t.fg_accent.alpha(0.18)
        } else {
            t.bg_elevated
        })
        .border(1.0, t.border_subtle)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            with_gallery_mut(&k_z11, |g| {
                if g.one_to_one {
                    g.lightbox_camera = ViewerCamera::default();
                    g.one_to_one = false;
                } else {
                    g.lightbox_camera = zoom_camera_at(
                        g.lightbox_camera,
                        2.0,
                        stage_rect.center(),
                        stage_rect,
                        MIN_ZOOM,
                        MAX_ZOOM,
                    );
                    g.one_to_one = true;
                }
            });
            tx.instant();
        })
        .child(
            text("1:1")
                .font(text_xs_mono(weight::MEDIUM))
                .color(if local.one_to_one {
                    t.fg_accent
                } else {
                    t.fg_primary
                }),
        );

    let k_zin = lightbox_key.to_owned();
    let zoom_in = media_image::chrome_icon_btn(
        t,
        format!("{lightbox_key}/lb-zoom-in"),
        "Zoom in (+)",
        icons::zoom_in(14.0, t.fg_primary),
        false,
        local.lightbox_camera.zoom >= MAX_ZOOM - 0.01,
        move |_s, tx| {
            with_gallery_mut(&k_zin, |g| {
                let next = (g.lightbox_camera.zoom * 1.25).min(MAX_ZOOM);
                g.lightbox_camera = zoom_camera_at(
                    g.lightbox_camera,
                    next,
                    stage_rect.center(),
                    stage_rect,
                    MIN_ZOOM,
                    MAX_ZOOM,
                );
                g.one_to_one = false;
            });
            tx.instant();
        },
    );

    let copy_path = slide.path.clone();
    let k_copy = lightbox_key.to_owned();
    let copy_btn = media_image::chrome_icon_btn(
        t,
        format!("{lightbox_key}/lb-copy"),
        "Copy path",
        if local.copied {
            icons::check(14.0, t.status_success_fg)
        } else {
            icons::copy(14.0, t.fg_primary)
        },
        false,
        false,
        move |_s, tx| {
            tx.copy(copy_path.clone());
            with_gallery_mut(&k_copy, |g| g.copied = true);
            tx.instant();
        },
    );

    let close_btn = media_image::chrome_icon_btn(
        t,
        format!("{lightbox_key}/lb-close"),
        "Close lightbox (Escape)",
        icons::x(16.0, t.fg_primary),
        false,
        false,
        make_close(),
    );

    let top_bar = row()
        .key(format!("{lightbox_key}/top-bar"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(10.0)
        .pt(LIGHTBOX_SAFE_TOP)
        .pb(10.0)
        .px(20.0)
        .child(counter_pill)
        .child(title_block)
        .child(
            row()
                .items_center()
                .gap(4.0)
                .child(zoom_out)
                .child(zoom_reset)
                .child(zoom_1to1)
                .child(zoom_in)
                .child(el().w(1.0).h(16.0).fill(t.border_subtle))
                .child(copy_btn)
                .child(close_btn),
        );

    // ---- Center stage with prev / next buttons ----
    let prev_idx = if active_idx == 0 { count - 1 } else { active_idx - 1 };
    let next_idx = (active_idx + 1) % count;

    let lb_prev_k = lightbox_key.to_owned();
    let prev_btn = if count > 1 {
        el().key(format!("{lightbox_key}/lb-prev"))
            .role("button")
            .label("Previous slide (Left arrow)")
            .size(40.0, 40.0)
            .center()
            .radius(radius::FULL)
            .fill(t.bg_elevated.alpha(0.9))
            .border(1.0, t.border_default)
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Some(entry) = s.session.media_lightboxes.get_mut(&lb_prev_k) {
                    entry.active_index = prev_idx;
                }
                with_gallery_mut(&lb_prev_k, |g| {
                    g.lightbox_camera = ViewerCamera::default();
                    g.one_to_one = false;
                });
                tx.instant();
            })
            .child(icons::chevron_left(20.0, t.fg_primary))
    } else {
        el().size(40.0, 40.0)
    };

    let lb_next_k = lightbox_key.to_owned();
    let next_btn = if count > 1 {
        el().key(format!("{lightbox_key}/lb-next"))
            .role("button")
            .label("Next slide (Right arrow)")
            .size(40.0, 40.0)
            .center()
            .radius(radius::FULL)
            .fill(t.bg_elevated.alpha(0.9))
            .border(1.0, t.border_default)
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Some(entry) = s.session.media_lightboxes.get_mut(&lb_next_k) {
                    entry.active_index = next_idx;
                }
                with_gallery_mut(&lb_next_k, |g| {
                    g.lightbox_camera = ViewerCamera::default();
                    g.one_to_one = false;
                });
                tx.instant();
            })
            .child(icons::chevron_right(20.0, t.fg_primary))
    } else {
        el().size(40.0, 40.0)
    };

    let k_wheel = lightbox_key.to_owned();
    let k_drag = lightbox_key.to_owned();
    let k_dbl = lightbox_key.to_owned();
    let stage_surface = media_image::render_visual_surface(
        t,
        format!("{lightbox_key}/lb-surface-{active_idx}"),
        slide,
        local.lightbox_camera,
        None,
        false,
    );

    let center_viewport = el()
        .key(format!("{lightbox_key}/lb-stage"))
        .size(stage_w, stage_h)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .clip_soft(0.0)
        .cursor(if local.lightbox_camera.zoom > 1.01 {
            Cursor::Grab
        } else {
            Cursor::Default
        })
        .on_wheel(move |_s: &mut State, ev: WheelEvent, tx: &mut Tx| {
            let factor = if ev.dy < 0.0 { 1.15 } else { 1.0 / 1.15 };
            let changed = with_gallery_mut(&k_wheel, |g| {
                let prev = g.lightbox_camera.zoom;
                let prev_one = g.one_to_one;
                let next = (prev * factor).clamp(MIN_ZOOM, MAX_ZOOM);
                if (next - prev).abs() < 1e-4 {
                    return false;
                }
                g.lightbox_camera = zoom_camera_at(
                    g.lightbox_camera,
                    next,
                    [ev.x, ev.y],
                    stage_rect,
                    MIN_ZOOM,
                    MAX_ZOOM,
                );
                g.one_to_one = false;
                (g.lightbox_camera.zoom - prev).abs() >= 1e-4 || prev_one
            });
            if changed {
                tx.instant();
            } else {
                tx.live_only();
            }
            true
        })
        .on_double_press(move |_s: &mut State, tx: &mut Tx| {
            with_gallery_mut(&k_dbl, |g| {
                if g.lightbox_camera.zoom > 1.05 {
                    g.lightbox_camera = ViewerCamera::default();
                } else {
                    g.lightbox_camera = zoom_camera_at(
                        g.lightbox_camera,
                        2.0,
                        stage_rect.center(),
                        stage_rect,
                        MIN_ZOOM,
                        MAX_ZOOM,
                    );
                }
                g.one_to_one = false;
            });
            tx.instant();
        })
        .on_drag(move |_s: &mut State, drag: &mut Drag, tx: &mut Tx| {
            if drag.phase != Phase::Move {
                tx.live_only();
                return;
            }
            let rect = MediaRect::new(0.0, 0.0, drag.w.max(1.0), drag.h.max(1.0));
            let changed = with_gallery_mut(&k_drag, |g| {
                if g.lightbox_camera.zoom <= 1.01 {
                    return false;
                }
                let prev_pan = g.lightbox_camera.pan;
                g.lightbox_camera = pan_camera_by(
                    g.lightbox_camera,
                    [drag.dx * 0.12, drag.dy * 0.12],
                    rect,
                    MIN_ZOOM,
                    MAX_ZOOM,
                );
                (g.lightbox_camera.pan[0] - prev_pan[0]).abs() >= 1e-4
                    || (g.lightbox_camera.pan[1] - prev_pan[1]).abs() >= 1e-4
            });
            if changed {
                tx.instant();
            } else {
                tx.live_only();
            }
        })
        .child(stage_surface);

    let middle = row()
        .key(format!("{lightbox_key}/middle"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_center()
        .center()
        .gap(16.0)
        .px(16.0)
        .child(prev_btn)
        .child(center_viewport)
        .child(next_btn);

    // ---- Bottom filmstrip (72x54 thumbnails) ----
    let mut filmstrip = row()
        .key(format!("{lightbox_key}/filmstrip"))
        .items_center()
        .gap(8.0)
        .px(20.0)
        .py(12.0)
        .scroll_x();

    for (idx, sl) in slides.iter().enumerate() {
        let is_cur = idx == active_idx;
        let lb_jump = lightbox_key.to_owned();
        let art = media_image::render_visual_surface(
            t,
            format!("{lightbox_key}/film-art-{idx}"),
            sl,
            ViewerCamera::default(),
            None,
            true,
        );
        let item = el()
            .key(format!("{lightbox_key}/film-{idx}"))
            .role("button")
            .label(format!("Slide {}: {}", idx + 1, sl.title))
            .size(72.0, 54.0)
            .radius(6.0)
            .fill(t.bg_layer_2)
            .border(
                if is_cur { 2.0 } else { 1.0 },
                if is_cur { t.fg_accent } else { t.border_subtle },
            )
            .opacity(if is_cur { 1.0 } else { 0.68 })
            .clip_soft(0.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Some(entry) = s.session.media_lightboxes.get_mut(&lb_jump) {
                    entry.active_index = idx;
                }
                with_gallery_mut(&lb_jump, |g| {
                    g.lightbox_camera = ViewerCamera::default();
                    g.one_to_one = false;
                });
                tx.instant();
            })
            .child(art);
        filmstrip = filmstrip.child(item);
    }

    // ---- Keyboard handler for lightbox modal ----
    let k_key = lightbox_key.to_owned();
    let modal_shell = col()
        .key(format!("{lightbox_key}/modal"))
        .role("dialog")
        .label(format!("Image lightbox: {}", slide.title))
        .w_full()
        .h_full()
        .fill(t.bg_page.alpha(0.94))
        .no_focus_ring()
        .focusable(true)
        .escape_band(EscapeBand::MODAL)
        .modal_tx(true, make_close())
        .on_escape(make_close())
        .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
            Key::Left => {
                if count > 1
                    && let Some(entry) = s.session.media_lightboxes.get_mut(&k_key)
                {
                    entry.active_index = if entry.active_index == 0 {
                        count - 1
                    } else {
                        entry.active_index - 1
                    };
                    with_gallery_mut(&k_key, |g| {
                        g.lightbox_camera = ViewerCamera::default();
                        g.one_to_one = false;
                    });
                    tx.instant();
                }
                true
            }
            Key::Right => {
                if count > 1
                    && let Some(entry) = s.session.media_lightboxes.get_mut(&k_key)
                {
                    entry.active_index = (entry.active_index + 1) % count;
                    with_gallery_mut(&k_key, |g| {
                        g.lightbox_camera = ViewerCamera::default();
                        g.one_to_one = false;
                    });
                    tx.instant();
                }
                true
            }
            Key::Text(ch) if ch == "+" || ch == "=" => {
                with_gallery_mut(&k_key, |g| {
                    let next = (g.lightbox_camera.zoom * 1.25).min(MAX_ZOOM);
                    g.lightbox_camera = zoom_camera_at(
                        g.lightbox_camera,
                        next,
                        stage_rect.center(),
                        stage_rect,
                        MIN_ZOOM,
                        MAX_ZOOM,
                    );
                });
                tx.instant();
                true
            }
            Key::Text(ch) if ch == "-" => {
                with_gallery_mut(&k_key, |g| {
                    let next = (g.lightbox_camera.zoom / 1.25).max(MIN_ZOOM);
                    g.lightbox_camera = zoom_camera_at(
                        g.lightbox_camera,
                        next,
                        stage_rect.center(),
                        stage_rect,
                        MIN_ZOOM,
                        MAX_ZOOM,
                    );
                });
                tx.instant();
                true
            }
            Key::Text(ch) if ch == "0" => {
                with_gallery_mut(&k_key, |g| {
                    g.lightbox_camera = ViewerCamera::default();
                    g.one_to_one = false;
                });
                tx.instant();
                true
            }
            _ => false,
        })
        .child(top_bar)
        .child(middle)
        .child(
            el().w_full()
                .center()
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(filmstrip),
        );

    let overlay = el()
        .key(format!("{lightbox_key}/overlay"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(scrim_color())
        .transition(overlay_fade_transition())
        .child(modal_shell);

    host.portal(OVERLAY_MODALS, overlay)
}
