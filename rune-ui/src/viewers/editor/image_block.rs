//! Document image block with async attachment rasterization (`note_images`), interactive
//! left/right width resize handles, lightbox expand trigger, and editable caption.
//!
//! Ports `crates/desktop/ui/src/components/editor/ImageBlock.ts`.

use std::cell::RefCell;
use std::collections::HashMap;

use rune::{Cursor, Cx, Drag, El, Key, KeyEvent, Phase, SurfaceFit, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{radius, text_xs, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, button};
use crate::viewers::editor::blocks::{self, DocBlock, DocBlockKind};
use crate::viewers::editor::note_images::{self, ImageLoadState};

const MIN_IMAGE_WIDTH: f32 = 160.0;
const MAX_IMAGE_WIDTH: f32 = 960.0;
const DEFAULT_IMAGE_WIDTH: f32 = 560.0;

#[derive(Clone, Debug, Default)]
struct ImageUiState {
    dragging: bool,
    drag_start_width: f32,
    live_width: Option<f32>,
    editing_caption: bool,
    caption_draft: String,
    url_draft: String,
}

thread_local! {
    static IMG_UI: RefCell<HashMap<String, ImageUiState>> = RefCell::new(HashMap::new());
}

fn img_key(doc_id: &str, block_id: &str) -> String {
    format!("{doc_id}::{block_id}")
}

fn get_ui(k: &str) -> ImageUiState {
    IMG_UI.with(|m| m.borrow().get(k).cloned().unwrap_or_default())
}

fn update_ui(s: &mut State, k: &str, f: impl FnOnce(&mut ImageUiState)) {
    IMG_UI.with(|m| {
        let mut map = m.borrow_mut();
        let st = map.entry(k.to_owned()).or_default();
        f(st);
    });
    let rev = s.ui.highlighted_index("editor-image-rev");
    s.ui.set_highlighted_index("editor-image-rev", rev.wrapping_add(1));
}

fn open_lightbox(s: &mut State, doc_id: &str, url: &str, tx: &mut Tx) {
    let blocks = blocks::cached_blocks(s, doc_id);
    let images = blocks::collect_doc_images(&blocks);
    let idx = images.iter().position(|(u, _)| u == url).unwrap_or(0);
    s.viewers.editor.lightbox.images = if images.is_empty() {
        vec![(url.to_owned(), String::new())]
    } else {
        images
    };
    s.viewers.editor.lightbox.index = idx;
    s.viewers.editor.lightbox.open = true;
    tx.instant();
}

/// Frozen seam (`CONTRACT.md`): render an image block (empty placeholder, loading shimmer,
/// error retry, or loaded image with resize handles, hover expand -> lightbox, and caption).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, block: &DocBlock) -> El {
    let _rev = s.ui.highlighted_index("editor-image-rev");
    let t = tok(cx);
    let (url, caption) = match &block.kind {
        DocBlockKind::Image { url, caption } => (url.as_str(), caption.as_str()),
        _ => ("", ""),
    };

    let ikey = img_key(doc_id, &block.id);
    let ui = get_ui(&ikey);

    // 1. Empty URL placeholder
    if url.trim().is_empty() {
        return view_empty_placeholder(cx, doc_id, block, &ikey, &ui);
    }

    let load_state = note_images::get_image_state(doc_id, url);
    let extra = blocks::block_extra(doc_id, &block.id);
    let width = ui
        .live_width
        .or(extra.preview_width)
        .unwrap_or(DEFAULT_IMAGE_WIDTH)
        .clamp(MIN_IMAGE_WIDTH, MAX_IMAGE_WIDTH);

    let media_el = match load_state {
        None => {
            // Not yet dispatched: click-to-load & immediate fetch card
            let d_load = doc_id.to_owned();
            let u_load = url.to_owned();
            row()
                .key(format!("editor-img-pending-{doc_id}-{}", block.id))
                .w(width)
                .h(180.0)
                .radius(radius::LG)
                .bg(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .items_center()
                .justify_center()
                .gap(8.0)
                .cursor(Cursor::Pointer)
                .child(icons::image(18.0, t.fg_tertiary))
                .child(text("Load image", text_xs(weight::MEDIUM), t.fg_secondary))
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    note_images::ensure_image(s2, &d_load, &u_load);
                    tx.instant();
                })
        }
        Some(ImageLoadState::Loading) => row()
            .key(format!("editor-img-loading-{doc_id}-{}", block.id))
            .w(width)
            .h(200.0)
            .radius(radius::LG)
            .bg(t.bg_layer_2)
            .border(1.0, t.border_subtle)
            .items_center()
            .justify_center()
            .gap(8.0)
            .child(icons::loader_2(16.0, t.fg_tertiary))
            .child(text("Loading image…", text_xs(weight::NORMAL), t.fg_tertiary)),
        Some(ImageLoadState::Error(err)) => {
            let d_retry = doc_id.to_owned();
            let u_retry = url.to_owned();
            let u_open = url.to_owned();
            let is_http = url.starts_with("http://") || url.starts_with("https://");
            let mut err_row = row()
                .key(format!("editor-img-err-{doc_id}-{}", block.id))
                .w_full()
                .max_w(width)
                .p(12.0)
                .radius(radius::LG)
                .bg(t.bg_layer_1)
                .border(1.0, t.border_default)
                .items_center()
                .justify_between()
                .gap(10.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(icons::image(16.0, t.status_danger_fg))
                        .child(
                            text(err, text_xs(weight::NORMAL), t.fg_secondary)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                );
            if is_http {
                err_row = err_row.child(
                    button(cx, "Open URL", ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("editor-img-open-{doc_id}-{}", block.id))
                        .on_press(move |_s2: &mut State, tx: &mut Tx| {
                            let _ = tx.open_url(&u_open);
                        }),
                );
            } else {
                err_row = err_row.child(
                    button(cx, "Retry", ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("editor-img-retry-{doc_id}-{}", block.id))
                        .on_press(move |s2: &mut State, tx: &mut Tx| {
                            note_images::retry_image(s2, &d_retry, &u_retry);
                            tx.instant();
                        }),
                );
            }
            err_row
        }
        Some(ImageLoadState::Ready {
            pixels,
            natural_w,
            natural_h,
            ..
        }) => {
            let aspect = if natural_w > 0 && natural_h > 0 {
                natural_h as f32 / natural_w as f32
            } else {
                0.62
            };
            let display_h = (width * aspect).clamp(96.0, 620.0);

            let d_lb = doc_id.to_owned();
            let u_lb = url.to_owned();
            let d_lb2 = doc_id.to_owned();
            let u_lb2 = url.to_owned();

            // Left & right resize handles
            let left_handle = resize_handle(cx, doc_id, &block.id, &ikey, width, -1.0, "left");
            let right_handle = resize_handle(cx, doc_id, &block.id, &ikey, width, 1.0, "right");

            let expand_btn = button(
                cx,
                icons::maximize_2(13.0, t.fg_primary),
                ButtonVariant::Secondary,
                ButtonSize::IconXs,
            )
            .key(format!("editor-img-expand-{doc_id}-{}", block.id))
            .group_opacity(0.0, 1.0)
            .on_press(move |s2: &mut State, tx: &mut Tx| {
                open_lightbox(s2, &d_lb2, &u_lb2, tx);
            });

            let img_surface = el()
                .key(format!("editor-img-px-{doc_id}-{}", block.id))
                .w(width)
                .h(display_h)
                .radius(radius::LG)
                .bg(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .pixels_fit(&pixels, SurfaceFit::Fit)
                .cursor(Cursor::Pointer)
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    open_lightbox(s2, &d_lb, &u_lb, tx);
                });

            let framed = col()
                .w(width)
                .hover_group()
                .child(img_surface)
                .child(expand_btn.absolute((width - 34.0).max(6.0), 8.0));

            row()
                .key(format!("editor-img-row-{doc_id}-{}", block.id))
                .items_center()
                .gap(4.0)
                .hover_group()
                .child(left_handle)
                .child(framed)
                .child(right_handle)
        }
    };

    // Caption row (editable on click)
    let caption_el = view_caption_row(cx, doc_id, block, &ikey, caption, &ui);

    col()
        .key(format!("editor-img-{doc_id}-{}", block.id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .py(4.0)
        .child(media_el)
        .child(caption_el)
}

fn resize_handle(
    cx: &Cx<State>,
    doc_id: &str,
    block_id: &str,
    ikey: &str,
    cur_width: f32,
    sign: f32,
    side: &str,
) -> El {
    let t = tok(cx);
    let k_drag = ikey.to_owned();
    let d_id = doc_id.to_owned();
    let b_id = block_id.to_owned();

    el()
        .key(format!("editor-img-resize-{side}-{doc_id}-{block_id}"))
        .w(6.0)
        .h(48.0)
        .radius(radius::FULL)
        .bg(t.border_strong)
        .group_opacity(0.0, 0.85)
        .cursor(Cursor::EwResize)
        .on_drag(move |s2: &mut State, d: &mut Drag, tx: &mut Tx| match d.phase {
            Phase::Down => {
                update_ui(s2, &k_drag, |u| {
                    u.dragging = true;
                    u.drag_start_width = u.live_width.unwrap_or(cur_width);
                });
            }
            Phase::Move => {
                let mut next_w = cur_width;
                update_ui(s2, &k_drag, |u| {
                    next_w = (u.drag_start_width + d.dx * sign * 2.0)
                        .clamp(MIN_IMAGE_WIDTH, MAX_IMAGE_WIDTH);
                    u.live_width = Some(next_w);
                });
                blocks::set_block_extra_preview_width(&d_id, &b_id, next_w);
                tx.instant();
            }
            Phase::Up => {
                let final_w = get_ui(&k_drag).live_width;
                update_ui(s2, &k_drag, |u| {
                    u.dragging = false;
                });
                if let Some(w) = final_w {
                    blocks::update_image_props(s2, &d_id, &b_id, None, None, Some(w), tx);
                }
            }
        })
}

fn view_caption_row(
    cx: &Cx<State>,
    doc_id: &str,
    block: &DocBlock,
    ikey: &str,
    caption: &str,
    ui: &ImageUiState,
) -> El {
    let t = tok(cx);
    let cap_key = format!("editor-img-cap-{doc_id}-{}", block.id);
    if ui.editing_caption {
        let k_key = ikey.to_owned();
        let d_key = doc_id.to_owned();
        let b_key = block.id.clone();
        let k_paste = ikey.to_owned();

        return row()
            .key(cap_key)
            .w_full()
            .max_w(480.0)
            .px(8.0)
            .py(3.0)
            .radius(radius::SM)
            .bg(t.bg_layer_2)
            .border(1.0, t.ring)
            .focusable(true)
            .cursor(Cursor::Text)
            .child(
                text(
                    if ui.caption_draft.is_empty() {
                        "Add a caption…"
                    } else {
                        ui.caption_draft.as_str()
                    },
                    text_xs(weight::NORMAL),
                    if ui.caption_draft.is_empty() {
                        t.fg_tertiary
                    } else {
                        t.fg_secondary
                    },
                )
                .truncate()
                .grow(1.0)
                .min_w(0.0),
            )
            .on_paste(move |s2: &mut State, pasted: &str, tx: &mut Tx| {
                let clean = pasted.replace(['\r', '\n'], " ");
                update_ui(s2, &k_paste, |u| u.caption_draft.push_str(&clean));
                tx.instant();
            })
            .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                    update_ui(s2, &k_key, |u| u.caption_draft.push_str(ch));
                    tx.instant();
                    true
                }
                Key::Backspace => {
                    update_ui(s2, &k_key, |u| {
                        u.caption_draft.pop();
                    });
                    tx.instant();
                    true
                }
                Key::Enter => {
                    let final_cap = get_ui(&k_key).caption_draft;
                    update_ui(s2, &k_key, |u| u.editing_caption = false);
                    blocks::update_image_props(s2, &d_key, &b_key, None, Some(final_cap), None, tx);
                    tx.blur();
                    true
                }
                Key::Escape => {
                    update_ui(s2, &k_key, |u| u.editing_caption = false);
                    tx.blur();
                    true
                }
                _ => false,
            });
    }

    let k_click = ikey.to_owned();
    let cur_cap = caption.to_owned();
    let ck_focus = cap_key.clone();
    row()
        .key(cap_key)
        .px(6.0)
        .py(2.0)
        .radius(radius::SM)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Text)
        .child(text(
            if caption.is_empty() {
                "Add a caption…"
            } else {
                caption
            },
            text_xs(weight::NORMAL),
            if caption.is_empty() {
                t.fg_tertiary
            } else {
                t.fg_secondary
            },
        ))
        .on_press(move |s2: &mut State, tx: &mut Tx| {
            update_ui(s2, &k_click, |u| {
                u.editing_caption = true;
                u.caption_draft = cur_cap.clone();
            });
            tx.focus(ck_focus.clone(), true);
        })
}

fn view_empty_placeholder(
    cx: &Cx<State>,
    doc_id: &str,
    block: &DocBlock,
    ikey: &str,
    ui: &ImageUiState,
) -> El {
    let t = tok(cx);
    let url_input_key = format!("editor-img-url-in-{doc_id}-{}", block.id);
    let uik = url_input_key.clone();
    let k_key = ikey.to_owned();
    let k_paste = ikey.to_owned();
    let k_set = ikey.to_owned();
    let d_set = doc_id.to_owned();
    let b_set = block.id.clone();
    let d_enter = doc_id.to_owned();
    let b_enter = block.id.clone();

    row()
        .key(format!("editor-img-empty-{doc_id}-{}", block.id))
        .w_full()
        .p(12.0)
        .radius(radius::LG)
        .bg(t.bg_layer_1)
        .border(1.0, t.border_default)
        .items_center()
        .gap(10.0)
        .child(icons::image(18.0, t.fg_tertiary))
        .child(
            row()
                .key(url_input_key)
                .grow(1.0)
                .min_w(0.0)
                .px(8.0)
                .py(5.0)
                .radius(radius::SM)
                .bg(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .focusable(true)
                .cursor(Cursor::Text)
                .child(
                    text(
                        if ui.url_draft.is_empty() {
                            "Paste image URL or attachments/… path"
                        } else {
                            ui.url_draft.as_str()
                        },
                        text_xs(weight::NORMAL),
                        if ui.url_draft.is_empty() {
                            t.fg_tertiary
                        } else {
                            t.fg_primary
                        },
                    )
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
                )
                .on_press(move |_s2: &mut State, tx: &mut Tx| {
                    tx.focus(uik.clone(), true);
                })
                .on_paste(move |s2: &mut State, pasted: &str, tx: &mut Tx| {
                    let clean = pasted.trim().to_owned();
                    update_ui(s2, &k_paste, |u| u.url_draft = clean);
                    tx.instant();
                })
                .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                    Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                        update_ui(s2, &k_key, |u| u.url_draft.push_str(ch));
                        tx.instant();
                        true
                    }
                    Key::Backspace => {
                        update_ui(s2, &k_key, |u| {
                            u.url_draft.pop();
                        });
                        tx.instant();
                        true
                    }
                    Key::Enter => {
                        let next_url = get_ui(&k_key).url_draft.trim().to_owned();
                        if !next_url.is_empty() {
                            blocks::update_image_props(
                                s2,
                                &d_enter,
                                &b_enter,
                                Some(next_url.clone()),
                                None,
                                None,
                                tx,
                            );
                            note_images::ensure_image(s2, &d_enter, &next_url);
                        }
                        true
                    }
                    _ => false,
                }),
        )
        .child(
            button(cx, "Embed", ButtonVariant::Secondary, ButtonSize::Xs)
                .key(format!("editor-img-embed-{doc_id}-{}", block.id))
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    let next_url = get_ui(&k_set).url_draft.trim().to_owned();
                    if !next_url.is_empty() {
                        blocks::update_image_props(
                            s2,
                            &d_set,
                            &b_set,
                            Some(next_url.clone()),
                            None,
                            None,
                            tx,
                        );
                        note_images::ensure_image(s2, &d_set, &next_url);
                    }
                }),
        )
}
