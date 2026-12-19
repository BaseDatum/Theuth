//! ImageCompareCard (before/after wipe slider via `rune_kit::media_viewer::ViewerMode::SplitWipe`).
//! Lane: `session-media`.
//! React source: `crates/desktop/ui/src/components/media/image/ImageCompareCard.tsx`.

#![allow(dead_code, unused_variables)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune::{
    Color, Cursor, Cx, Drag, El, Key, KeyEvent, LineCap, LiveRev, Phase, PointerEvent, Shape, Tx,
    canvas_with_live, col, el, row, spacer, text,
};
use rune_kit::media_viewer::{
    AspectRatio, MediaRect, ViewerCamera, ViewerMode, WipeOrientation, compute_viewer_layout,
    hit_test_wipe_handle, screen_to_wipe_position, zoom_camera_at,
};
use serde_json::Value;

use crate::app::State;
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind, media_annotations, media_image};
use crate::theme::{Tok, radius, text_px, text_xs, text_xs_mono, tok, weight};

// ---------------------------------------------------------------------------
// Per-card compare state
// ---------------------------------------------------------------------------

const MIN_ZOOM: f32 = 1.0;
const MAX_ZOOM: f32 = 6.0;
const WIPE_HIT_SLOP: f32 = 18.0;

#[derive(Clone, Debug)]
pub(crate) struct CompareCardState {
    pub position: f32,
    pub orientation: WipeOrientation,
    pub dragging: bool,
    pub handle_hovered: bool,
    pub camera: ViewerCamera,
    pub seeded: bool,
    live_hover: Arc<AtomicBool>,
    chrome_rev: LiveRev,
}

impl Default for CompareCardState {
    fn default() -> Self {
        Self {
            position: 0.5,
            orientation: WipeOrientation::Vertical,
            dragging: false,
            handle_hovered: false,
            camera: ViewerCamera::default(),
            seeded: false,
            live_hover: Arc::new(AtomicBool::new(false)),
            chrome_rev: LiveRev::new(),
        }
    }
}

thread_local! {
    static COMPARE_STORE: RefCell<BTreeMap<String, CompareCardState>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn with_compare_mut<R>(key: &str, f: impl FnOnce(&mut CompareCardState) -> R) -> R {
    COMPARE_STORE.with(|store| {
        let mut map = store.borrow_mut();
        let st = map.entry(key.to_owned()).or_default();
        f(st)
    })
}

fn snapshot_compare(key: &str) -> CompareCardState {
    with_compare_mut(key, |st| st.clone())
}

fn seed_compare_once(key: &str, entry: &Entry) {
    with_compare_mut(key, |st| {
        if st.seeded {
            return;
        }
        st.seeded = true;
        if let EntryKind::Tool {
            input,
            output,
            meta,
            ..
        } = &entry.kind
        {
            let pos = output
                .as_ref()
                .and_then(|o| o.get("position").or_else(|| o.get("wipe_position")))
                .or_else(|| meta.get("position").or_else(|| meta.get("wipe_position")))
                .or_else(|| input.get("position"))
                .and_then(Value::as_f64);
            if let Some(p) = pos {
                let norm = if p > 1.0 { p / 100.0 } else { p };
                st.position = (norm as f32).clamp(0.0, 1.0);
            }
            let orient = output
                .as_ref()
                .and_then(|o| o.get("orientation"))
                .or_else(|| meta.get("orientation"))
                .or_else(|| input.get("orientation"))
                .and_then(Value::as_str);
            if matches!(orient, Some("horizontal" | "Horizontal" | "h")) {
                st.orientation = WipeOrientation::Horizontal;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Frozen seam: `media_compare::view`
// ---------------------------------------------------------------------------

/// Renders `ImageCompareCard` with before/after wipe slider (`ViewerMode::SplitWipe`),
/// horizontal/vertical orientation toggle, draggable wipe handle (`hit_test_wipe_handle`),
/// A/B badges, percentage pill, zoom controls, annotation toggle, and "Open in pane".
///
/// Frozen seam signature from `CONTRACT.md` / `src/session/media_compare.rs`.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = tok(cx);
    let spec = media_image::extract_image_media_spec(entry);
    let key = format!("media-cmp:{}:{}", ctx.pane_leaf, spec.card_id);

    seed_compare_once(&key, entry);
    media_annotations::seed_notes_once(&key, spec.initial_notes.clone(), spec.initial_annotating);
    media_annotations::maybe_fetch_notes_rpc(s, &key, &spec.card_id, ctx.session_id);

    let st = snapshot_compare(&key);
    let annotating = media_annotations::is_annotating(&key);
    let (note_count, agent_notes) = media_annotations::note_counts(&key);
    let is_agent_driven = spec.agent_notice.is_some() || agent_notes > 0;
    let accent = if is_agent_driven {
        t.share_amber
    } else {
        t.fg_accent
    };

    let stage_w = (ctx.pane_width - 48.0).clamp(280.0, 760.0);
    let aspect = match (spec.primary.width, spec.primary.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => AspectRatio::new(w as f32, h as f32),
        _ => AspectRatio::new(16.0, 10.0),
    };
    let stage_h = (stage_w / (aspect.width / aspect.height)).clamp(220.0, 420.0);

    let before_slide = spec.compare_before.clone().unwrap_or_else(|| {
        let mut b = spec.primary.clone();
        b.variant = media_image::VisualVariant::Before;
        b.title = spec.before_label.clone();
        b
    });
    let mut after_slide = spec.primary.clone();
    after_slide.variant = media_image::VisualVariant::After;

    let layout = compute_viewer_layout(
        [stage_w, stage_h],
        aspect,
        ViewerMode::SplitWipe,
        st.camera,
        st.position,
        st.orientation,
        0.0,
    );
    let stage_rect = layout.primary.stage;

    // ---- Header toolbar ----
    let mut left = row().items_center().gap(6.0).grow(1.0).min_w(0.0);
    left = left.child(
        row()
            .items_center()
            .gap(4.0)
            .px(6.0)
            .py(2.0)
            .radius(5.0)
            .fill(accent.alpha(0.14))
            .border(1.0, accent.alpha(0.32))
            .child(icons::sliders_horizontal(11.0, accent))
            .child(
                text("Compare")
                    .font(text_px(10.5, 14.0, weight::SEMIBOLD))
                    .color(accent),
            ),
    );
    left = left.child(
        text(spec.title.clone())
            .font(text_xs(weight::MEDIUM))
            .color(t.fg_primary)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );
    if let Some(notice) = &spec.agent_notice {
        left = left.child(
            row()
                .items_center()
                .gap(4.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.share_amber.alpha(0.16))
                .border(1.0, t.share_amber.alpha(0.4))
                .child(icons::sparkles(11.0, t.share_amber))
                .child(
                    text(notice.clone())
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.share_amber)
                        .truncate(),
                ),
        );
    }

    // Orientation segmented toggle (Vertical L|R vs Horizontal T/B)
    let k_vert = key.clone();
    let k_horiz = key.clone();
    let is_vert = st.orientation == WipeOrientation::Vertical;
    let orient_toggle = row()
        .key(format!("{key}/orient-toggle"))
        .items_center()
        .gap(2.0)
        .padding(2.0)
        .radius(6.0)
        .fill(t.bg_layer_2)
        .child(
            row()
                .key(format!("{key}/orient-v"))
                .role("button")
                .label("Vertical split wipe (left / right)")
                .help("Left / Right wipe")
                .items_center()
                .gap(3.0)
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .fill(if is_vert {
                    t.bg_elevated
                } else {
                    Color::TRANSPARENT
                })
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    with_compare_mut(&k_vert, |c| c.orientation = WipeOrientation::Vertical);
                    tx.instant();
                })
                .child(icons::columns_2(12.0, if is_vert { t.fg_primary } else { t.fg_tertiary }))
                .child(
                    text("L|R")
                        .font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(if is_vert { t.fg_primary } else { t.fg_tertiary }),
                ),
        )
        .child(
            row()
                .key(format!("{key}/orient-h"))
                .role("button")
                .label("Horizontal split wipe (top / bottom)")
                .help("Top / Bottom wipe")
                .items_center()
                .gap(3.0)
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .fill(if !is_vert {
                    t.bg_elevated
                } else {
                    Color::TRANSPARENT
                })
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    with_compare_mut(&k_horiz, |c| c.orientation = WipeOrientation::Horizontal);
                    tx.instant();
                })
                .child(
                    text("T/B")
                        .font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(if !is_vert { t.fg_primary } else { t.fg_tertiary }),
                ),
        );

    // Zoom controls
    let zoom_pct = (st.camera.zoom * 100.0).round() as u32;
    let k_zout = key.clone();
    let zoom_out = media_image::chrome_icon_btn(
        t,
        format!("{key}/zoom-out"),
        "Zoom out",
        icons::zoom_out(13.0, t.fg_secondary),
        false,
        st.camera.zoom <= MIN_ZOOM + 0.01,
        move |_s, tx| {
            with_compare_mut(&k_zout, |c| {
                let next = (c.camera.zoom / 1.25).max(MIN_ZOOM);
                c.camera = zoom_camera_at(c.camera, next, stage_rect.center(), stage_rect, MIN_ZOOM, MAX_ZOOM);
            });
            tx.instant();
        },
    );

    let k_reset = key.clone();
    let reset_btn = row()
        .key(format!("{key}/reset"))
        .role("button")
        .label("Reset compare & zoom")
        .help("Reset split to 50% and zoom to 100%")
        .items_center()
        .px(6.0)
        .h(24.0)
        .radius(5.0)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            with_compare_mut(&k_reset, |c| {
                c.position = 0.5;
                c.camera = ViewerCamera::default();
            });
            tx.instant();
        })
        .child(
            text(format!("{zoom_pct}%"))
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_secondary),
        );

    let k_zin = key.clone();
    let zoom_in = media_image::chrome_icon_btn(
        t,
        format!("{key}/zoom-in"),
        "Zoom in",
        icons::zoom_in(13.0, t.fg_secondary),
        false,
        st.camera.zoom >= MAX_ZOOM - 0.01,
        move |_s, tx| {
            with_compare_mut(&k_zin, |c| {
                let next = (c.camera.zoom * 1.25).min(MAX_ZOOM);
                c.camera = zoom_camera_at(c.camera, next, stage_rect.center(), stage_rect, MIN_ZOOM, MAX_ZOOM);
            });
            tx.instant();
        },
    );

    // Annotate toggle
    let k_ann = key.clone();
    let ann_btn = media_image::chrome_icon_btn(
        t,
        format!("{key}/annotate"),
        "Annotate comparison",
        icons::message_square_plus(13.0, if annotating { t.fg_accent } else { t.fg_secondary }),
        annotating,
        false,
        move |_s, tx| {
            media_annotations::toggle_annotating(&k_ann);
            tx.instant();
        },
    );

    // Open in pane
    let open_session = ctx.session_id.to_owned();
    let open_leaf = ctx.pane_leaf.to_owned();
    let open_cid = spec.card_id.clone();
    let open_title = spec.title.clone();
    let open_path = spec.primary.path.clone();
    let open_pane = media_image::chrome_icon_btn(
        t,
        format!("{key}/open-pane"),
        "Open comparison in pane",
        icons::app_window(13.0, t.fg_secondary),
        false,
        false,
        move |s, tx| {
            let local_ctx = CardCtx {
                session_id: &open_session,
                pane_leaf: &open_leaf,
                read_only: false,
                compact: false,
                wide: false,
                pane_width: 0.0,
            };
            media_image::open_media_in_pane(s, &local_ctx, &open_cid, &open_title, &open_path, "compare", tx);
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
        .child(orient_toggle)
        .child(zoom_out)
        .child(reset_btn)
        .child(zoom_in)
        .child(ann_btn)
        .child(open_pane);

    // ---- Split-wipe comparison stage ----
    let stage = view_compare_stage(
        s,
        cx,
        &key,
        &spec.card_id,
        ctx.session_id,
        ctx.read_only,
        &before_slide,
        &after_slide,
        &spec.before_label,
        &spec.after_label,
        stage_w,
        stage_h,
        aspect,
        &st,
        accent,
        annotating,
        note_count,
    );

    // ---- Assemble card ----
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

    card = card.child(stage);

    if let Some(cap) = &spec.caption {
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
        "comparison",
        ctx.read_only,
        None,
    ) {
        card = card.child(notes_el);
    }

    card
}

#[allow(clippy::too_many_arguments)]
fn view_compare_stage(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    card_id: &str,
    session_id: &str,
    read_only: bool,
    before_slide: &media_image::ImageSlide,
    after_slide: &media_image::ImageSlide,
    before_label: &str,
    after_label: &str,
    stage_w: f32,
    stage_h: f32,
    aspect: AspectRatio,
    st: &CompareCardState,
    accent: Color,
    annotating: bool,
    note_count: usize,
) -> El {
    let t = tok(cx);
    let layout = compute_viewer_layout(
        [stage_w, stage_h],
        aspect,
        ViewerMode::SplitWipe,
        st.camera,
        st.position,
        st.orientation,
        0.0,
    );
    let primary = layout.primary;
    let secondary = layout.secondary.unwrap_or(primary);
    let pct = (st.position * 100.0).round() as u32;

    // Clipped Before (A) layer — placed using `primary.clip` from `compute_viewer_layout`
    let before_surface = media_image::render_visual_surface(
        t,
        format!("{key}/before-surface"),
        before_slide,
        st.camera,
        None,
        false,
    );
    let clip_a = el()
        .key(format!("{key}/clip-a"))
        .absolute(primary.clip.x, primary.clip.y)
        .size(primary.clip.width.max(0.0), primary.clip.height.max(0.0))
        .clip_soft(0.0)
        .child(
            el().absolute(
                primary.stage.x - primary.clip.x,
                primary.stage.y - primary.clip.y,
            )
            .size(primary.stage.width, primary.stage.height)
            .child(before_surface),
        );

    // Clipped After (B) layer — placed using `secondary.clip`
    let after_surface = media_image::render_visual_surface(
        t,
        format!("{key}/after-surface"),
        after_slide,
        st.camera,
        None,
        false,
    );
    let clip_b = el()
        .key(format!("{key}/clip-b"))
        .absolute(secondary.clip.x, secondary.clip.y)
        .size(secondary.clip.width.max(0.0), secondary.clip.height.max(0.0))
        .clip_soft(0.0)
        .child(
            el().absolute(
                secondary.stage.x - secondary.clip.x,
                secondary.stage.y - secondary.clip.y,
            )
            .size(secondary.stage.width, secondary.stage.height)
            .child(after_surface),
        );

    // Crisp 2px divider line & subtle shadow halo drawn via `canvas_with_live`
    let wipe_pos = st.position;
    let orientation = st.orientation;
    let dragging = st.dragging;
    let live_hover = st.live_hover.clone();
    let handle_bg = t.bg_elevated;
    let handle_fg = t.fg_primary;
    let shadow_col = t.bg_page.alpha(0.65);

    let divider_canvas =
        canvas_with_live(&st.chrome_rev, move |size: [f32; 2], _scale: f32, mut sh: Shape| {
            let [w, h] = size;
            if w <= 1.0 || h <= 1.0 {
                return sh;
            }
            let active_handle = dragging || live_hover.load(Ordering::Relaxed);
            let dyn_layout = compute_viewer_layout(
                [w, h],
                aspect,
                ViewerMode::SplitWipe,
                ViewerCamera::default(),
                wipe_pos,
                orientation,
                0.0,
            );
            if let Some((a, b)) = dyn_layout.wipe_divider {
                // Soft outer halo + crisp 2px accent line
                sh = sh.line(a, b, 4.0, LineCap::Butt, shadow_col);
                sh = sh.line(a, b, if active_handle { 2.5 } else { 2.0 }, LineCap::Butt, accent);
            }
            if let Some([hx, hy]) = dyn_layout.wipe_handle {
                let r = if active_handle { 18.0 } else { 17.0 };
                let outer = circle_pts([hx, hy], r + 1.5, 28);
                sh = sh.fill(outer, shadow_col);
                let disk = circle_pts([hx, hy], r, 28);
                sh = sh.fill(disk.clone(), handle_bg);
                sh = sh.stroke_with(disk, true, 2.0, LineCap::Round, accent);

                // Directional chevrons inside the 34x34 circular grab handle
                match orientation {
                    WipeOrientation::Vertical => {
                        sh = sh.stroke_with(
                            vec![[hx - 3.0, hy - 5.0], [hx - 8.0, hy], [hx - 3.0, hy + 5.0]],
                            false,
                            1.75,
                            LineCap::Round,
                            handle_fg,
                        );
                        sh = sh.stroke_with(
                            vec![[hx + 3.0, hy - 5.0], [hx + 8.0, hy], [hx + 3.0, hy + 5.0]],
                            false,
                            1.75,
                            LineCap::Round,
                            handle_fg,
                        );
                    }
                    WipeOrientation::Horizontal => {
                        sh = sh.stroke_with(
                            vec![[hx - 5.0, hy - 3.0], [hx, hy - 8.0], [hx + 5.0, hy - 3.0]],
                            false,
                            1.75,
                            LineCap::Round,
                            handle_fg,
                        );
                        sh = sh.stroke_with(
                            vec![[hx - 5.0, hy + 3.0], [hx, hy + 8.0], [hx + 5.0, hy + 3.0]],
                            false,
                            1.75,
                            LineCap::Round,
                            handle_fg,
                        );
                    }
                }
            }
            sh
        })
        .key(format!("{key}/wipe-chrome"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .paint_order(50);

    // Corner A/B badges
    let badge_a = el()
        .key(format!("{key}/badge-a"))
        .pin(Some(10.0), Some(10.0), None, None)
        .px(8.0)
        .py(3.0)
        .radius(6.0)
        .fill(t.bg_page.alpha(0.78))
        .border(1.0, t.border_subtle)
        .paint_order(60)
        .child(
            text(before_label.to_owned())
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(t.fg_primary),
        );

    let badge_b = el()
        .key(format!("{key}/badge-b"))
        .pin(None, Some(10.0), Some(10.0), None)
        .px(8.0)
        .py(3.0)
        .radius(6.0)
        .fill(t.bg_page.alpha(0.78))
        .border(1.0, t.border_subtle)
        .paint_order(60)
        .child(
            text(after_label.to_owned())
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(t.fg_primary),
        );

    // Bottom-center live percentage readout pill (`50%`)
    let pct_pill = el()
        .key(format!("{key}/pct-pill"))
        .pin(Some(0.0), None, Some(0.0), Some(10.0))
        .center()
        .paint_order(60)
        .child(
            row()
                .items_center()
                .gap(4.0)
                .px(9.0)
                .py(3.0)
                .radius(radius::FULL)
                .fill(t.bg_page.alpha(0.82))
                .border(1.0, t.border_subtle)
                .child(
                    text(format!("{pct}%"))
                        .font(text_xs_mono(weight::SEMIBOLD))
                        .color(t.fg_primary),
                ),
        );

    let stage_cursor = if annotating {
        Cursor::Crosshair
    } else {
        match st.orientation {
            WipeOrientation::Vertical => Cursor::ResizeEw,
            WipeOrientation::Horizontal => Cursor::ResizeNs,
        }
    };

    let k_move = key.to_owned();
    let k_leave = key.to_owned();
    let k_drag = key.to_owned();
    let k_key = key.to_owned();

    let mut stage = el()
        .key(format!("{key}/stage"))
        .role("slider")
        .label(format!("Before/after comparison wipe ({pct}%)"))
        .w_full()
        .h(stage_h)
        .fill(t.bg_layer_2)
        .clip_soft(0.0)
        .cursor(stage_cursor)
        .focusable(true)
        .on_key(move |_s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if media_annotations::handle_annotation_key(&k_key, ev, tx) {
                return true;
            }
            let step = if ev.mods.shift { 0.05 } else { 0.01 };
            let delta = match &ev.key {
                Key::Left | Key::Up => Some(-step),
                Key::Right | Key::Down => Some(step),
                Key::Home => {
                    with_compare_mut(&k_key, |c| c.position = 0.0);
                    tx.instant();
                    return true;
                }
                Key::End => {
                    with_compare_mut(&k_key, |c| c.position = 1.0);
                    tx.instant();
                    return true;
                }
                Key::Text(ch) if ch == "0" => {
                    with_compare_mut(&k_key, |c| c.position = 0.5);
                    tx.instant();
                    return true;
                }
                _ => None,
            };
            if let Some(d) = delta {
                with_compare_mut(&k_key, |c| {
                    c.position = (c.position + d).clamp(0.0, 1.0);
                });
                tx.instant();
                true
            } else {
                false
            }
        })
        .child(clip_a)
        .child(clip_b)
        .child(divider_canvas)
        .child(badge_a)
        .child(badge_b)
        .child(pct_pill);

    // Wipe pointer hover + drag when NOT drawing annotations
    if !annotating {
        stage = stage
            .on_pointer_move_local(move |_s: &mut State, ev: PointerEvent, tx: &mut Tx| {
                tx.live_only();
                if ev.w <= 1.0 || ev.h <= 1.0 {
                    return;
                }
                with_compare_mut(&k_move, |c| {
                    let dyn_layout = compute_viewer_layout(
                        [ev.w, ev.h],
                        aspect,
                        ViewerMode::SplitWipe,
                        c.camera,
                        c.position,
                        c.orientation,
                        0.0,
                    );
                    let hit = hit_test_wipe_handle([ev.x, ev.y], &dyn_layout, WIPE_HIT_SLOP);
                    if hit != c.handle_hovered {
                        c.handle_hovered = hit;
                        c.live_hover.store(hit, Ordering::Relaxed);
                        c.chrome_rev.bump();
                    }
                });
            })
            .on_hover_change(move |_s: &mut State, hovered: bool, tx: &mut Tx| {
                tx.live_only();
                if !hovered {
                    with_compare_mut(&k_leave, |c| {
                        if c.handle_hovered {
                            c.handle_hovered = false;
                            c.live_hover.store(false, Ordering::Relaxed);
                            c.chrome_rev.bump();
                        }
                    });
                }
            })
            .on_drag(move |_s: &mut State, drag: &mut Drag, tx: &mut Tx| {
                if drag.w <= 1.0 || drag.h <= 1.0 {
                    tx.live_only();
                    return;
                }
                let changed = with_compare_mut(&k_drag, |c| {
                    let prev_dragging = c.dragging;
                    let prev_pos = c.position;
                    let dyn_layout = compute_viewer_layout(
                        [drag.w, drag.h],
                        aspect,
                        ViewerMode::SplitWipe,
                        c.camera,
                        c.position,
                        c.orientation,
                        0.0,
                    );
                    match drag.phase {
                        Phase::Down => {
                            c.dragging = true;
                            c.position = screen_to_wipe_position(
                                [drag.x, drag.y],
                                dyn_layout.primary.stage,
                                c.orientation,
                            );
                        }
                        Phase::Move => {
                            if c.dragging {
                                c.position = screen_to_wipe_position(
                                    [drag.x, drag.y],
                                    dyn_layout.primary.stage,
                                    c.orientation,
                                );
                            }
                        }
                        Phase::Up => {
                            c.dragging = false;
                        }
                    }
                    c.dragging != prev_dragging || (c.position - prev_pos).abs() >= 1e-4
                });
                if changed {
                    tx.instant();
                } else {
                    tx.live_only();
                }
            });
    }

    if annotating || note_count > 0 {
        stage = stage.child(media_annotations::view_overlay(
            s,
            cx,
            key,
            card_id,
            session_id,
            st.camera,
            read_only,
            None,
        ));
    }

    stage
}

fn circle_pts(center: [f32; 2], radius_px: f32, segments: usize) -> Vec<[f32; 2]> {
    let n = segments.max(8);
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let theta = (i as f32 / n as f32) * std::f32::consts::TAU;
        let (sin, cos) = theta.sin_cos();
        pts.push([center[0] + radius_px * cos, center[1] + radius_px * sin]);
    }
    pts
}
