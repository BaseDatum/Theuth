//! `Attachments` and composer `HeldStrip` views: image thumbnails, file chips with size labels,
//! pasted-text cards with review dialog, upload tiles, drag-over banner, and image/PDF lightbox.
//!
//! Ported from:
//! - `crates/desktop/ui/src/components/chat/Attachments.tsx`
//! - `crates/desktop/ui/src/components/chat/HeldStrip.tsx`

use std::path::Path;

use rune::{
    Color, Cursor, Cx, El, Pixels, ScrollSpec, SurfaceFit, TextDecoration, TextEdit, Tx, col, el,
    row, spacer, text, text_input,
};

use crate::app::State;
use crate::composer::attach::{
    AttachChipProps, AttachRef, HeldItem, UploadItem, UploadStatus, attach_chip,
    decode_local_image, file_name, format_size, is_image_path, is_pdf_path, paste_text_label,
    paste_token, style_10, style_sm, style_xs, style_xs_mono,
};
use crate::icons;
use crate::theme::tok;

/// Lightweight view of a stored `ContextAttachment` occurrence (`Attachments.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextAttachmentView {
    pub target_id: String,
    pub name: String,
    pub mime: String,
    pub path: Option<String>,
    pub removed: bool,
}

/// One thumbnail or chip item rendered by `attachments_view` (`Item` in `Attachments.tsx`).
#[derive(Clone)]
pub struct AttachmentItem {
    pub key: String,
    pub name: String,
    pub path: Option<String>,
    pub size_bytes: Option<u64>,
    pub image: bool,
    pub pdf: bool,
    pub pixels: Option<Pixels>,
    pub image_failed: bool,
    pub occurrence: Option<ContextAttachmentView>,
}

impl AttachmentItem {
    pub fn from_path(key: String, path: String, size_bytes: Option<u64>, pixels: Option<Pixels>, image_failed: bool) -> Self {
        let name = file_name(&path).to_string();
        let image = is_image_path(&path);
        let pdf = is_pdf_path(&path);
        Self {
            key,
            name,
            path: Some(path),
            size_bytes,
            image,
            pdf,
            pixels,
            image_failed,
            occurrence: None,
        }
    }

    pub fn from_occurrence(key: String, occ: ContextAttachmentView, pixels: Option<Pixels>) -> Self {
        let image = (occ.mime.starts_with("image/") && occ.mime != "image/svg+xml")
            || occ.path.as_deref().is_some_and(is_image_path);
        let pdf = occ.mime == "application/pdf"
            || occ.path.as_deref().is_some_and(is_pdf_path);
        Self {
            key,
            name: occ.name.clone(),
            path: occ.path.clone(),
            size_bytes: None,
            image,
            pdf,
            pixels,
            image_failed: false,
            occurrence: Some(occ),
        }
    }
}

/// Media item shown inside the full-viewport `Lightbox` (`Lightbox` in `Attachments.tsx`).
#[derive(Clone)]
pub struct LightboxItem {
    pub name: String,
    pub path: Option<String>,
    pub image: bool,
    pub pdf: bool,
    pub pixels: Option<Pixels>,
    pub removed: bool,
    pub can_remove_from_context: bool,
    pub target_id: Option<String>,
}

fn spawn_lightbox_decode(path: String) {
    let match_path = path.clone();
    crate::bg::spawn_then_if(
        "theuth-lightbox-decode",
        move || decode_local_image(Path::new(&path), 1600).map(|(_, _, px)| px),
        move |s, px, tx| {
            if let (Some(px), Some(lb)) = (px, s.attach.lightbox.as_mut())
                && lb.path.as_deref() == Some(match_path.as_str())
            {
                lb.pixels = Some(px);
                tx.instant();
                return true;
            }
            false
        },
    );
}

impl LightboxItem {
    pub fn from_ref(r: &AttachRef) -> Self {
        let image = is_image_path(&r.title) || is_image_path(&r.id);
        let pdf = is_pdf_path(&r.title) || is_pdf_path(&r.id);
        let pixels = if image && rune::is_headless() {
            decode_local_image(Path::new(&r.id), 1600).map(|(_, _, px)| px)
        } else {
            if image {
                spawn_lightbox_decode(r.id.clone());
            }
            None
        };
        Self {
            name: r.title.clone(),
            path: Some(r.id.clone()),
            image,
            pdf,
            pixels,
            removed: false,
            can_remove_from_context: false,
            target_id: None,
        }
    }

    pub fn from_attachment(item: &AttachmentItem) -> Self {
        let pixels = item.pixels.clone().or_else(|| {
            if item.image && rune::is_headless() {
                item.path
                    .as_deref()
                    .and_then(|p| decode_local_image(Path::new(p), 1600).map(|(_, _, px)| px))
            } else {
                None
            }
        });
        if item.image && !rune::is_headless() && let Some(p) = item.path.clone() {
            spawn_lightbox_decode(p);
        }
        Self {
            name: item.name.clone(),
            path: item.path.clone(),
            image: item.image,
            pdf: item.pdf,
            pixels,
            removed: item.occurrence.as_ref().is_some_and(|o| o.removed),
            can_remove_from_context: item.occurrence.as_ref().is_some_and(|o| !o.removed),
            target_id: item.occurrence.as_ref().map(|o| o.target_id.clone()),
        }
    }
}

/// Composer seam (`CONTRACT.md`): `crate::composer::attach::attachments(s, cx)`.
///
/// Renders the composer's held attachments strip (`HeldStrip.tsx` + `Attachments.tsx`),
/// drag-over drop banner, pasted-text review dialog, and media lightbox.
/// Returns a zero-height hidden element when nothing is held and no overlay is open.
pub fn attachments(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let has_strip = s.attach.has_held() || s.attach.drag_over;
    let has_overlays = s.attach.lightbox.is_some() || s.attach.text_editor.is_some();

    if !has_strip && !has_overlays {
        return el().key("composer/attachments-empty").h(0.0).hidden(true);
    }

    let mut root = col().key("composer/attachments").w_full();

    if s.attach.drag_over {
        root = root.child(drop_banner(s, cx));
    }

    if s.attach.has_held() {
        let mut strip = row()
            .key("composer/held-strip")
            .w_full()
            .flex_wrap()
            .items_end()
            .gap(12.0)
            .px(8.0)
            .pt(8.0)
            .pb(4.0);

        if let Some(pinned) = &s.attach.pinned {
            strip = strip.child(attach_chip(
                s,
                cx,
                AttachChipProps {
                    key_scope: "composer/pinned",
                    item: pinned,
                    again: false,
                    remove_held_key: None,
                },
            ));
        }

        for (held_key, item) in &s.attach.held {
            let k = *held_key;
            let (inner, remove_what) = match item {
                HeldItem::Text { text: body } => (
                    text_card(k, body, t),
                    format!("pasted text #{k}"),
                ),
                HeldItem::Ref(r) => (
                    attach_chip(
                        s,
                        cx,
                        AttachChipProps {
                            key_scope: "composer/held",
                            item: r,
                            again: false,
                            remove_held_key: None,
                        },
                    ),
                    r.title.clone(),
                ),
                HeldItem::File {
                    path,
                    name,
                    width,
                    height,
                    size_bytes,
                    pixels,
                    image_failed,
                } => {
                    let att = AttachmentItem {
                        key: format!("held-file-{k}"),
                        name: name.clone(),
                        path: Some(path.clone()),
                        size_bytes: *size_bytes,
                        image: is_image_path(path),
                        pdf: is_pdf_path(path),
                        pixels: pixels.clone(),
                        image_failed: *image_failed,
                        occurrence: None,
                    };
                    let view = if att.image && !att.image_failed {
                        composer_image_thumb(&att, *width, *height, t)
                    } else {
                        file_chip(&att, false, t, None)
                    };
                    (view, format!("attachment {name}"))
                }
            };

            let wrapped = el()
                .key(format!("composer/held-item-{k}"))
                .child(inner)
                .child(held_corner_remove(
                    format!("composer/held-remove-{k}"),
                    remove_what,
                    t,
                    move |s: &mut State, _tx: &mut Tx| {
                        s.attach.remove_held(k);
                    },
                ));
            strip = strip.child(wrapped);
        }

        for upload in &s.attach.uploads {
            let uid_cancel = upload.id.clone();
            let uid_retry = upload.id.clone();
            let what = match upload.status {
                UploadStatus::Error(_) => upload.name.clone(),
                UploadStatus::Uploading => format!("upload of {}", upload.name),
            };
            let tile = el()
                .key(format!("composer/upload-wrap-{}", upload.id))
                .child(upload_tile(upload, t, move |s: &mut State, _tx: &mut Tx| {
                    s.attach.retry_upload(&uid_retry);
                }))
                .child(held_corner_remove(
                    format!("composer/upload-remove-{}", upload.id),
                    what,
                    t,
                    move |s: &mut State, _tx: &mut Tx| {
                        s.attach.cancel_upload(&uid_cancel);
                    },
                ));
            strip = strip.child(tile);
        }

        root = root.child(strip);
    }

    if let Some((edit_key, edit_buf)) = &s.attach.text_editor {
        root = root.child(pasted_text_dialog(*edit_key, edit_buf, t));
    }

    if let Some(lb) = &s.attach.lightbox {
        root = root.child(lightbox_modal(lb, cx));
    }

    root
}

/// Transcript/message attachment list (`Attachments` in `Attachments.tsx`).
/// Renders images as `max-h-64` thumbnails with hover-reveal corner `×` and non-images/removed
/// occurrences as rounded name chips with `View` / `View original`.
pub fn attachments_view(
    items: &[AttachmentItem],
    _s: &State,
    cx: &mut Cx<State>,
    compact_thumb: bool,
) -> El {
    let t = tok(cx);
    if items.is_empty() {
        return el().h(0.0).hidden(true);
    }
    let mut wrap = row().w_full().flex_wrap().gap(8.0);
    for item in items {
        let removed = item.occurrence.as_ref().is_some_and(|o| o.removed);
        let removable = item.occurrence.as_ref().is_some_and(|o| !o.removed);
        if !removed && item.image && item.path.is_some() && !item.image_failed {
            let corner_ctrl = removable.then(|| transcript_corner_remove(item, t));
            let max_h = if compact_thumb { 80.0 } else { 256.0 };
            wrap = wrap.child(transcript_image_thumb(item, max_h, t, corner_ctrl));
        } else {
            let chip_ctrl = removable.then(|| transcript_chip_remove(item, t));
            wrap = wrap.child(file_chip(item, removed, t, chip_ctrl));
        }
    }
    wrap
}

// ---- Drag-over drop indicator -------------------------------------------------------------------

fn drop_banner(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let label = if s.attach.dragging_paths.is_empty() {
        "Drop files to attach".to_string()
    } else if s.attach.dragging_paths.len() == 1 {
        let name = s.attach.dragging_paths[0]
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".into());
        format!("Drop to attach {name}")
    } else {
        format!("Drop to attach {} files", s.attach.dragging_paths.len())
    };
    row()
        .key("composer/drop-banner")
        .w_full()
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(8.0)
        .mb(4.0)
        .radius(t.radius)
        .fill(t.fg_accent.alpha(0.10))
        .border(1.5, t.fg_accent)
        .child(icons::file_up(16.0, t.fg_accent))
        .child(
            text(label)
                .font(style_xs(500.0))
                .color(t.fg_accent)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
}

// ---- Chip & thumbnail pieces (`Attachments.tsx`) ------------------------------------------------

/// Name chip (`Chip` in `Attachments.tsx`):
/// `flex min-w-0 items-center gap-1 rounded-lg bg-layer-2 pl-2 text-sm`
fn file_chip(
    item: &AttachmentItem,
    removed: bool,
    t: &crate::theme::Tok,
    control: Option<El>,
) -> El {
    let viewable = item.path.is_some() && (item.image || item.pdf);
    let fg = if removed { t.fg_tertiary } else { t.fg_secondary };

    let mut chip = row()
        .key(format!("attach/chip/{}", item.key))
        .max_w(260.0)
        .min_w(0.0)
        .items_center()
        .gap(4.0)
        .pl(8.0)
        .radius(t.radius)
        .fill(t.bg_layer_2);

    if removed {
        chip = chip.child(
            text("Removed from context ·")
                .font(style_sm(400.0).italic())
                .color(t.fg_tertiary)
                .py(4.0),
        );
    } else {
        let icon = if item.pdf {
            icons::file_text(14.0, t.fg_secondary)
        } else {
            icons::file(14.0, t.fg_secondary)
        };
        chip = chip.child(icon);
    }

    chip = chip.child(
        text(item.name.clone())
            .font(style_sm(400.0))
            .color(fg)
            .py(4.0)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );

    if let Some(bytes) = item.size_bytes {
        chip = chip.child(
            text(format_size(bytes))
                .font(style_xs(400.0))
                .color(t.fg_tertiary),
        );
    }

    if viewable {
        let view_label = if removed { "View original" } else { "View" };
        let lb_item = LightboxItem::from_attachment(item);
        let view_btn = el()
            .key(format!("attach/view/{}", item.key))
            .role("button")
            .label(format!("{view_label}: {}", item.name))
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .min_h(28.0)
            .px(8.0)
            .center()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.attach.lightbox = Some(lb_item.clone());
            })
            .child(
                text(view_label)
                    .font(style_xs(400.0))
                    .color(fg)
                    .text_decoration(TextDecoration::underline(0..view_label.len())),
            );
        chip = chip.child(view_btn);
    } else {
        chip = chip.pr(8.0);
    }

    if let Some(ctrl) = control {
        chip = chip.child(ctrl);
    }

    chip
}

/// Composer-strip image thumbnail (`max-h-20` = 80px, `rounded-xl`, click opens lightbox).
fn composer_image_thumb(
    item: &AttachmentItem,
    width: u32,
    height: u32,
    t: &crate::theme::Tok,
) -> El {
    let lb_item = LightboxItem::from_attachment(item);
    let media = match &item.pixels {
        Some(px) => {
            let h = 80.0_f32;
            let w = if width > 0 && height > 0 {
                (h * (width as f32 / height as f32)).clamp(40.0, 180.0)
            } else {
                80.0
            };
            el().size(w, h)
                .radius(t.radius + 4.0)
                .clip_rounded(t.radius + 4.0)
                .pixels_fit(px, SurfaceFit::Fill)
                .border(1.0, t.border_subtle)
        }
        None => el()
            .size(96.0, 80.0)
            .radius(t.radius + 4.0)
            .fill(t.bg_layer_2),
    };

    let mut box_el = el()
        .key(format!("composer/thumb/{}", item.key))
        .role("button")
        .label(format!("Open image: {}", item.name))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .radius(t.radius + 4.0)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.attach.lightbox = Some(lb_item.clone());
        })
        .child(media);

    if let Some(bytes) = item.size_bytes {
        let size_badge = el()
            .pin(None, None, Some(4.0), Some(4.0))
            .px(5.0)
            .py(1.0)
            .radius(6.0)
            .fill(t.bg_layer_1.alpha(0.85))
            .child(
                text(format_size(bytes))
                    .font(style_10(500.0))
                    .color(t.fg_secondary),
            );
        box_el = box_el.child(size_badge);
    }

    box_el
}

/// Transcript image thumbnail (`Thumb` in `Attachments.tsx`: `max-h-64 rounded-xl`, `hover_group`).
fn transcript_image_thumb(
    item: &AttachmentItem,
    max_h: f32,
    t: &crate::theme::Tok,
    control: Option<El>,
) -> El {
    let lb_item = LightboxItem::from_attachment(item);
    let media = match &item.pixels {
        Some(px) => {
            let (pw, ph) = px.size();
            let h = if ph > 0 { (ph as f32).min(max_h) } else { max_h.min(160.0) };
            let w = if pw > 0 && ph > 0 {
                (h * (pw as f32 / ph as f32)).clamp(48.0, 360.0)
            } else {
                128.0
            };
            el().size(w, h)
                .radius(t.radius + 4.0)
                .clip_rounded(t.radius + 4.0)
                .pixels_fit(px, SurfaceFit::Fit)
        }
        None => el()
            .size(128.0, 96.0)
            .radius(t.radius + 4.0)
            .fill(t.bg_layer_2),
    };

    let trigger = el()
        .key(format!("attach/thumb-btn/{}", item.key))
        .role("button")
        .label(format!("Open image: {}", item.name))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.attach.lightbox = Some(lb_item.clone());
        })
        .child(media);

    let mut group = el()
        .key(format!("attach/thumb/{}", item.key))
        .hover_group()
        .child(trigger);

    if let Some(ctrl) = control {
        group = group.child(ctrl);
    }
    group
}

/// Corner `×` on held composer items (`Remove` in `HeldStrip.tsx`):
/// `absolute -top-1.5 -right-1.5 flex size-5 items-center justify-center rounded-full bg-foreground text-background`
fn held_corner_remove(
    key: String,
    what: String,
    t: &crate::theme::Tok,
    on_remove: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .role("button")
        .label(format!("Remove {what}"))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .pin(None, Some(-6.0), Some(-6.0), None)
        .size(20.0, 20.0)
        .center()
        .radius(9999.0)
        .fill(t.foreground)
        .hover_brightness(1.12)
        .press_brightness(0.9)
        .on_press(on_remove)
        .child(icons::x(12.0, t.background))
}

/// Hover-revealed corner `×` on transcript image thumbnails (`Attachments.tsx`).
fn transcript_corner_remove(item: &AttachmentItem, t: &crate::theme::Tok) -> El {
    let label = format!(
        "Remove {} from context: {}",
        if item.image { "image" } else { "document" },
        item.name
    );
    let target_id = item
        .occurrence
        .as_ref()
        .map(|o| o.target_id.clone())
        .unwrap_or_default();
    el().key(format!("attach/corner-rm/{}", item.key))
        .role("button")
        .label(label)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .pin(None, Some(4.0), Some(4.0), None)
        .size(24.0, 24.0)
        .center()
        .radius(9999.0)
        .fill(t.bg_layer_1.alpha(0.9))
        .hover_fill(t.bg_layer_1)
        .shadow(1.0, 4.0, t.fg_primary.alpha(0.14))
        .group_opacity(0.0, 1.0)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.attach.status_notice = Some(format!("Remove context target: {target_id}"));
        })
        .child(icons::x(14.0, t.fg_primary))
}

fn transcript_chip_remove(item: &AttachmentItem, t: &crate::theme::Tok) -> El {
    let label = format!(
        "Remove {} from context: {}",
        if item.image { "image" } else { "document" },
        item.name
    );
    let target_id = item
        .occurrence
        .as_ref()
        .map(|o| o.target_id.clone())
        .unwrap_or_default();
    el().key(format!("attach/chip-rm/{}", item.key))
        .role("button")
        .label(label)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(24.0, 24.0)
        .mr(2.0)
        .center()
        .radius(9999.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.bg_layer_3)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.attach.status_notice = Some(format!("Remove context target: {target_id}"));
        })
        .child(icons::x(14.0, t.fg_tertiary))
}

// ---- Pasted text card + review dialog (`TextCard` in `HeldStrip.tsx`) ---------------------------

fn text_card(n: u64, body: &str, t: &crate::theme::Tok) -> El {
    let first = body.trim_start().split('\n').next().unwrap_or("");
    let detail = paste_text_label(body);
    let body_owned = body.to_string();
    col()
        .key(format!("composer/text-card-{n}"))
        .role("button")
        .label(format!("Pasted text #{n}: {detail}"))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .w(176.0)
        .h(80.0)
        .gap(4.0)
        .px(12.0)
        .py(8.0)
        .radius(t.radius + 4.0)
        .fill(t.bg_layer_1)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .border(1.0, t.border_subtle)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let mut ed = TextEdit::default();
            ed.replace_text(body_owned.clone());
            s.attach.text_editor = Some((n, ed));
            tx.focus("composer/paste-editor-input", false);
        })
        .child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .child(icons::file_text(14.0, t.fg_secondary))
                .child(text("Pasted text").font(style_xs(500.0)).color(t.foreground))
                .child(spacer())
                .child(
                    text(format!("#{n} · {detail}"))
                        .font(style_xs(400.0))
                        .color(t.fg_tertiary),
                ),
        )
        .child(
            text(first.to_string())
                .font(style_xs_mono(400.0))
                .color(t.fg_secondary)
                .w(152.0)
                .max_lines(2)
                .wrap(),
        )
}

fn pasted_text_dialog(n: u64, edit: &TextEdit, t: &crate::theme::Tok) -> El {
    let detail = paste_text_label(&edit.text);
    let tok_label = paste_token(n);
    let can_save = !edit.text.trim().is_empty();

    let dialog = col()
        .key("composer/paste-editor-dialog")
        .role("dialog")
        .label(format!("Pasted text #{n}"))
        .w(600.0)
        .max_h(520.0)
        .padding(20.0)
        .gap(12.0)
        .radius(t.radius + 4.0)
        .fill(t.popover)
        .border(1.0, t.border)
        .shadow(12.0, 28.0, t.fg_primary.alpha(0.18))
        .modal_tx(true, |s: &mut State, _tx: &mut Tx| {
            s.attach.text_editor = None;
        })
        .on_escape(|s: &mut State, _tx: &mut Tx| {
            s.attach.text_editor = None;
        })
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text(format!("Pasted text #{n}"))
                        .font(style_sm(600.0))
                        .color(t.fg_primary),
                )
                .child(
                    text(format!("{detail} · sent where {tok_label} stands in your message"))
                        .font(style_xs(400.0))
                        .color(t.fg_secondary),
                ),
        )
        .child(
            col()
                .w_full()
                .h(300.0)
                .min_h(0.0)
                .radius(t.radius - 2.0)
                .fill(t.bg_layer_2)
                .border(1.0, t.border)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    text_input(edit, style_xs_mono(400.0))
                        .key("composer/paste-editor-input")
                        .label(format!("Pasted text #{n}"))
                        .color(t.fg_primary)
                        .w_full()
                        .min_h(280.0)
                        .padding(10.0)
                        .return_inserts_newline(true)
                        .on_edit(|s: &mut State| {
                            &mut s
                                .attach
                                .text_editor
                                .as_mut()
                                .expect("text_editor present while editing")
                                .1
                        }),
                ),
        )
        .child(
            row()
                .w_full()
                .justify_end()
                .gap(8.0)
                .child(spacer())
                .child(
                    el().key("composer/paste-editor-cancel")
                        .role("button")
                        .label("Cancel")
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .h(32.0)
                        .px(12.0)
                        .center()
                        .radius(t.radius - 2.0)
                        .fill(Color::TRANSPARENT)
                        .hover_fill(t.accent)
                        .press_fill(t.bg_layer_3)
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            s.attach.text_editor = None;
                        })
                        .child(text("Cancel").font(style_sm(500.0)).color(t.fg_primary)),
                )
                .child(
                    el().key("composer/paste-editor-done")
                        .role("button")
                        .label("Done")
                        .focusable(can_save)
                        .disabled(!can_save)
                        .press_on_return()
                        .cursor(if can_save { Cursor::Pointer } else { Cursor::Default })
                        .h(32.0)
                        .px(14.0)
                        .center()
                        .radius(t.radius - 2.0)
                        .fill(t.primary)
                        .opacity(if can_save { 1.0 } else { 0.45 })
                        .hover_brightness(if can_save { 1.08 } else { 1.0 })
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            if let Some((k, ed)) = s.attach.text_editor.take() {
                                if !ed.text.trim().is_empty() {
                                    s.attach.update_held_text(k, ed.text.clone());
                                }
                            }
                        })
                        .child(text("Done").font(style_sm(500.0)).color(t.primary_foreground)),
                ),
        );

    el().key("composer/paste-editor-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(t.fg_primary.alpha(0.42))
        .child(dialog)
}

// ---- Upload tile (`UploadTile` in `HeldStrip.tsx`) ----------------------------------------------

fn upload_tile(
    upload: &UploadItem,
    t: &crate::theme::Tok,
    on_retry: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let failed = matches!(upload.status, UploadStatus::Error(_));
    let help_text = match &upload.status {
        UploadStatus::Error(err) => err.clone(),
        UploadStatus::Uploading => upload.name.clone(),
    };
    let aria_label = match &upload.status {
        UploadStatus::Error(err) => format!("{} failed to upload: {err}", upload.name),
        UploadStatus::Uploading => format!("Uploading {}", upload.name),
    };

    let mut tile = col()
        .key(format!("composer/upload-tile-{}", upload.id))
        .role("status")
        .label(aria_label)
        .help(help_text)
        .size(80.0, 80.0)
        .center()
        .gap(4.0)
        .radius(t.radius + 4.0)
        .clip_rounded(t.radius + 4.0)
        .fill(t.bg_layer_1)
        .border(
            1.0,
            if failed {
                t.status_danger_fg.alpha(0.6)
            } else {
                t.border_subtle
            },
        );

    if let Some(preview) = &upload.preview {
        tile = tile.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .pixels_fit(preview, SurfaceFit::Fill)
                .opacity(0.4),
        );
    }

    if failed {
        let retry_btn = col()
            .key(format!("composer/upload-retry-{}", upload.id))
            .role("button")
            .label(format!("Retry {}", upload.name))
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .items_center()
            .gap(2.0)
            .px(4.0)
            .radius(t.radius - 2.0)
            .on_press(on_retry)
            .child(icons::alert_circle(16.0, t.status_danger_fg))
            .child(
                row()
                    .items_center()
                    .gap(2.0)
                    .child(icons::rotate_cw(12.0, t.status_danger_fg))
                    .child(text("Retry").font(style_10(500.0)).color(t.status_danger_fg)),
            );
        tile = tile.child(retry_btn);
    } else {
        tile = tile.child(icons::loader_circle(20.0, t.fg_secondary));
    }

    tile.child(
        text(upload.name.clone())
            .font(style_10(400.0))
            .color(t.fg_secondary)
            .w(68.0)
            .truncate()
            .align(rune::Align::Center),
    )
}

// ---- Full-viewport media Lightbox (`Lightbox` in `Attachments.tsx`) -----------------------------

fn lightbox_modal(item: &LightboxItem, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let (win_w, win_h) = cx.window_size();
    let max_media_w = (win_w - 32.0).max(200.0);
    let max_media_h = (win_h - 128.0).max(160.0);

    let close_btn = el()
        .key("attach/lightbox-close")
        .role("button")
        .label("Close")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .pin(None, Some(12.0), Some(12.0), None)
        .size(44.0, 44.0)
        .center()
        .radius(9999.0)
        .fill(t.bg_layer_1.alpha(0.8))
        .hover_fill(t.bg_layer_1)
        .press_fill(t.bg_layer_2)
        .shadow(2.0, 8.0, t.fg_primary.alpha(0.16))
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.attach.lightbox = None;
        })
        .child(icons::x(20.0, t.fg_primary));

    let media = if item.image {
        if let Some(px) = &item.pixels {
            let (pw, ph) = px.size();
            let (w, h) = if pw > 0 && ph > 0 {
                let scale = (max_media_w / pw as f32)
                    .min(max_media_h / ph as f32)
                    .min(1.0);
                ((pw as f32 * scale).max(64.0), (ph as f32 * scale).max(64.0))
            } else {
                (max_media_w.min(640.0), max_media_h.min(480.0))
            };
            el().size(w, h)
                .radius(t.radius + 4.0)
                .clip_rounded(t.radius + 4.0)
                .pixels_fit(px, SurfaceFit::Fit)
        } else {
            col()
                .px(16.0)
                .py(12.0)
                .radius(t.radius + 4.0)
                .fill(t.bg_layer_1)
                .child(
                    text(format!("Preview unavailable: {}", item.name))
                        .font(style_sm(400.0))
                        .color(t.fg_secondary),
                )
        }
    } else if item.pdf {
        let open_path = item.path.clone().unwrap_or_default();
        col()
            .items_center()
            .gap(12.0)
            .px(24.0)
            .py(20.0)
            .radius(t.radius + 4.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border)
            .child(icons::file_text(32.0, t.fg_secondary))
            .child(
                text(item.name.clone())
                    .font(style_sm(500.0))
                    .color(t.fg_primary),
            )
            .child(
                row()
                    .key("attach/lightbox-open-pdf")
                    .role("button")
                    .label("Open PDF in system viewer")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .h(32.0)
                    .px(12.0)
                    .gap(6.0)
                    .items_center()
                    .radius(t.radius - 2.0)
                    .fill(t.bg_layer_2)
                    .hover_fill(t.bg_layer_3)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        let _ = tx.open_path(Path::new(&open_path));
                        s.attach.lightbox = None;
                    })
                    .child(icons::external_link(14.0, t.fg_primary))
                    .child(
                        text("Open in system viewer")
                            .font(style_xs(500.0))
                            .color(t.fg_primary),
                    ),
            )
    } else {
        col()
            .px(16.0)
            .py(12.0)
            .radius(t.radius + 4.0)
            .fill(t.bg_layer_1)
            .child(
                text(format!("Preview unavailable: {}", item.name))
                    .font(style_sm(400.0))
                    .color(t.fg_secondary),
            )
    };

    let mut stage = col().items_center().gap(8.0).child(media);

    if item.removed {
        stage = stage.child(
            text("Removed from context · archive only")
                .font(style_xs(400.0).italic())
                .color(t.fg_secondary),
        );
    } else if item.can_remove_from_context {
        let target_id = item.target_id.clone().unwrap_or_default();
        stage = stage.child(
            row()
                .key("attach/lightbox-remove")
                .role("button")
                .label("Remove from context")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .h(32.0)
                .px(12.0)
                .gap(6.0)
                .items_center()
                .radius(9999.0)
                .fill(t.bg_layer_1.alpha(0.85))
                .hover_fill(t.bg_layer_1)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.attach.status_notice = Some(format!("Remove context target: {target_id}"));
                    s.attach.lightbox = None;
                })
                .child(icons::trash_2(14.0, t.fg_primary))
                .child(
                    text("Remove from context")
                        .font(style_xs(500.0))
                        .color(t.fg_primary),
                ),
        );
    }

    el().key("attach/lightbox-backdrop")
        .role("dialog")
        .label(item.name.clone())
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(t.fg_primary.alpha(0.6))
        .modal_tx(true, |s: &mut State, _tx: &mut Tx| {
            s.attach.lightbox = None;
        })
        .on_escape(|s: &mut State, _tx: &mut Tx| {
            s.attach.lightbox = None;
        })
        .child(stage)
        .child(close_btn)
}
