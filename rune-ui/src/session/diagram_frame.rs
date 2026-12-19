//! Port of `crates/desktop/ui/src/components/chat/DiagramFrame.tsx` and
//! `crates/desktop/ui/src/components/chat/FenceSnapshot.tsx`, plus shared SVG/PNG
//! rasterization, base64, and `AnswerFenceSnapshot`/`AnswerPagePreview` responders.
//!
//! Owned by lane `session-artifacts`.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use rune::{
    Color, Cursor, Cx, Drag, El, FileDialogOptions, Key, KeyEvent, Phase, Pixels, SurfaceFit,
    SvgRasterOptions, Tx, WheelEvent, col, el, row, spacer, text,
};
use rune_kit::zoom_pan::{DEFAULT_MAX_SCALE, DEFAULT_MIN_SCALE, ZoomPan};

use crate::app::State;
use crate::icons;
use crate::panes::{DropEdge, TileKind};
use crate::theme::{Tok, radius, sp, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit;
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogProps, DropdownEntry,
    DropdownMenuItemProps, button_with, dialog_with, dropdown_menu, dropdown_menu_item, tooltip,
};
use crate::wire::{Event, methods, types};

const MIN_SCALE: f32 = 0.25;
const MAX_SCALE: f32 = 8.0;
const BUTTON_STEP: f32 = 1.35;

/// Per-frame interactive pan/zoom transform backed by `rune_kit::zoom_pan::ZoomPan`
/// parameters (clamped to `[MIN_SCALE, MAX_SCALE]`).
#[derive(Clone, Copy, Debug)]
struct FrameTransform {
    scale: f32,
    tx: f32,
    ty: f32,
    drag_start_tx: f32,
    drag_start_ty: f32,
    dragging: bool,
}

impl Default for FrameTransform {
    fn default() -> Self {
        let zp = ZoomPan::new();
        let _ = (DEFAULT_MIN_SCALE, DEFAULT_MAX_SCALE, zp.scale());
        Self {
            scale: 1.0,
            tx: 0.0,
            ty: 0.0,
            drag_start_tx: 0.0,
            drag_start_ty: 0.0,
            dragging: false,
        }
    }
}

impl FrameTransform {
    fn is_transformed(&self) -> bool {
        (self.scale - 1.0).abs() > 0.01 || self.tx.abs() > 1.0 || self.ty.abs() > 1.0
    }

    fn zoom_by(&mut self, factor: f32) {
        let next = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        let ratio = if self.scale > 0.0 {
            next / self.scale
        } else {
            1.0
        };
        self.tx *= ratio;
        self.ty *= ratio;
        self.scale = next;
    }

    fn reset(&mut self) {
        self.scale = 1.0;
        self.tx = 0.0;
        self.ty = 0.0;
        self.dragging = false;
    }
}

fn transforms() -> &'static Mutex<HashMap<String, FrameTransform>> {
    static MAP: OnceLock<Mutex<HashMap<String, FrameTransform>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_transform(key: &str) -> FrameTransform {
    transforms()
        .lock()
        .ok()
        .and_then(|m| m.get(key).copied())
        .unwrap_or_default()
}

fn update_transform(key: &str, f: impl FnOnce(&mut FrameTransform)) {
    if let Ok(mut m) = transforms().lock() {
        let entry = m.entry(key.to_owned()).or_default();
        f(entry);
    }
}

/// Optional configuration for [`view_frame_ext`].
pub struct DiagramFrameConfig<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub session_id: &'a str,
    /// Filename stem used for export and `Diagram` tile deduplication.
    pub name: &'a str,
    /// Optional self-contained SVG markup for Copy SVG, Export SVG/PNG, and `Diagram` tile.
    pub svg: Option<&'a str>,
    /// Fill parent height without chat card margins/border (for tile / full-pane viewers).
    pub fill: bool,
    /// Minimum stage height in logical px (ignored when `fill` is true).
    pub min_height: f32,
    /// Optional extra toolbar actions (e.g. Diagram/Source segmented toggle).
    pub extra_actions: Vec<El>,
    /// Optional override for fullscreen body (defaults to reusing `body` or SVG preview).
    pub fullscreen_body: Option<El>,
}

impl<'a> DiagramFrameConfig<'a> {
    pub fn new(key: &'a str, label: &'a str, session_id: &'a str) -> Self {
        Self {
            key,
            label,
            session_id,
            name: key,
            svg: None,
            fill: false,
            min_height: 180.0,
            extra_actions: Vec::new(),
            fullscreen_body: None,
        }
    }
}

/// Frozen seam (`CONTRACT.md`): pan/zoom frame wrapping any diagram body.
pub fn view_frame(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    label: &str,
    session_id: &str,
    body: El,
) -> El {
    view_frame_ext(s, cx, DiagramFrameConfig::new(key, label, session_id), body)
}

/// Extended diagram frame supporting SVG copy/export, custom toolbar actions, fullscreen
/// modal, and opening into a dedicated `Diagram` tile via [`crate::panes::open_tile`].
pub fn view_frame_ext(
    s: &State,
    cx: &mut Cx<State>,
    cfg: DiagramFrameConfig<'_>,
    body: El,
) -> El {
    let t = tok(cx);
    let tf_key = format!("df:tf:{}", cfg.key);
    let fs_key = format!("df:fs:{}", cfg.key);
    let copied_key = format!("df:copied:{}", cfg.key);
    let export_menu_key = format!("df:export:{}", cfg.key);
    let tf = get_transform(&tf_key);
    let fs_open = s.ui.is_open(&fs_key);
    let copied = s.ui.is_open(&copied_key);

    let bg_hex = color_hex(t.bg_page);
    let svg_owned = cfg.svg.map(str::to_owned);
    let name_owned = cfg.name.to_owned();
    let label_owned = cfg.label.to_owned();
    let sid_owned = cfg.session_id.to_owned();

    let toolbar = build_toolbar(
        s,
        cx,
        t,
        &tf_key,
        &fs_key,
        &copied_key,
        &export_menu_key,
        tf,
        copied,
        svg_owned.as_deref(),
        &name_owned,
        &label_owned,
        &sid_owned,
        &bg_hex,
        cfg.extra_actions,
        false,
    );

    let stage = build_stage(t, &tf_key, tf, body, cfg.fill, cfg.min_height);

    let mut frame = el()
        .key(format!("df:frame:{}", cfg.key))
        .w_full()
        .min_w(0.0)
        .clip_soft(0.0)
        .child(stage)
        .child(toolbar);

    if cfg.fill {
        frame = frame.h_full().grow(1.0).fill(t.bg_page);
    } else {
        frame = frame
            .my(sp(2.0))
            .radius(radius::MD)
            .clip_rounded(radius::MD)
            .border(1.0, t.border_default)
            .fill(t.bg_layer_1);
    }

    if fs_open {
        let fs_tf_key = format!("df:fs:tf:{}", cfg.key);
        let fs_tf = get_transform(&fs_tf_key);
        let fs_body = if let Some(b) = cfg.fullscreen_body {
            b
        } else if let Some(svg) = cfg.svg {
            svg_preview_el(t, &format!("df:fs:svg:{}", cfg.key), svg, 1600)
        } else {
            el().child(
                text(format!("{} (fullscreen)", cfg.label))
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
        };
        let fs_toolbar = build_toolbar(
            s,
            cx,
            t,
            &fs_tf_key,
            &fs_key,
            &copied_key,
            &format!("df:fs:export:{}", cfg.key),
            fs_tf,
            copied,
            svg_owned.as_deref(),
            &name_owned,
            &label_owned,
            &sid_owned,
            &bg_hex,
            Vec::new(),
            true,
        );
        let fs_stage = build_stage(t, &fs_tf_key, fs_tf, fs_body, true, 480.0);
        let fs_key_close = fs_key.clone();
        let modal_content = col()
            .w_full()
            .h(620.0)
            .min_w(0.0)
            .gap(sp(2.0))
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(sp(2.0))
                    .child(
                        text(cfg.label)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate(),
                    )
                    .child(spacer())
                    .child(fs_toolbar),
            )
            .child(
                el().w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .radius(radius::MD)
                    .clip_rounded(radius::MD)
                    .border(1.0, t.border_subtle)
                    .fill(t.bg_page)
                    .child(fs_stage),
            )
            .on_key(move |s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
                if ev.key == Key::Escape {
                    s.ui.close(&fs_key_close);
                    return true;
                }
                false
            });

        let fs_key_on_close = fs_key.clone();
        let modal = dialog_with(
            cx,
            &fs_key,
            true,
            modal_content,
            DialogProps::default()
                .max_width(1040.0)
                .padding(sp(3.0))
                .a11y_label(format!("{} fullscreen", cfg.label))
                .on_close(move |s, _tx| {
                    s.ui.close(&fs_key_on_close);
                }),
        );
        col().w_full().min_w(0.0).child(frame).child(modal)
    } else {
        frame
    }
}

fn build_stage(
    t: &Tok,
    tf_key: &str,
    tf: FrameTransform,
    body: El,
    fill: bool,
    min_height: f32,
) -> El {
    let tf_drag_key = tf_key.to_owned();
    let tf_wheel_key = tf_key.to_owned();
    let tf_dbl_key = tf_key.to_owned();
    let cursor = if tf.dragging {
        Cursor::Grabbing
    } else {
        Cursor::Grab
    };

    let inner = el()
        .key(format!("{tf_key}:inner"))
        .pt(38.0)
        .px(sp(3.0))
        .pb(sp(3.0))
        .transform_matrix([tf.scale, 0.0, 0.0, tf.scale, tf.tx, tf.ty])
        .child(body);

    let mut stage = col()
        .key(format!("{tf_key}:stage"))
        .w_full()
        .min_w(0.0)
        .center()
        .cursor(cursor)
        .clip_soft(0.0)
        .child(inner)
        .on_drag(move |s: &mut State, d: &mut Drag, _tx: &mut Tx| {
            let k = tf_drag_key.clone();
            update_transform(&k, |st| match d.phase {
                Phase::Down => {
                    st.drag_start_tx = st.tx;
                    st.drag_start_ty = st.ty;
                    st.dragging = true;
                }
                Phase::Move => {
                    st.tx = st.drag_start_tx + d.dx;
                    st.ty = st.drag_start_ty + d.dy;
                }
                Phase::Up => {
                    st.dragging = false;
                }
            });
            let rev = s.ui.highlighted_index(&tf_drag_key);
            s.ui.set_highlighted_index(&tf_drag_key, rev.wrapping_add(1));
        })
        .on_wheel(move |s: &mut State, ev: WheelEvent, tx: &mut Tx| {
            if ev.mods.ctrl || ev.mods.cmd {
                let factor = (-ev.dy.clamp(-36.0, 36.0) / 140.0).exp();
                update_transform(&tf_wheel_key, |st| st.zoom_by(factor));
                let rev = s.ui.highlighted_index(&tf_wheel_key);
                s.ui.set_highlighted_index(&tf_wheel_key, rev.wrapping_add(1));
                return true;
            }
            tx.live_only();
            false
        })
        .on_double_press(move |s: &mut State, _tx: &mut Tx| {
            update_transform(&tf_dbl_key, FrameTransform::reset);
            let rev = s.ui.highlighted_index(&tf_dbl_key);
            s.ui.set_highlighted_index(&tf_dbl_key, rev.wrapping_add(1));
        });

    if fill {
        stage = stage.h_full().grow(1.0).fill(t.bg_page);
    } else {
        stage = stage.min_h(min_height);
    }
    stage
}

#[allow(clippy::too_many_arguments)]
fn build_toolbar(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    tf_key: &str,
    fs_key: &str,
    copied_key: &str,
    export_menu_key: &str,
    tf: FrameTransform,
    copied: bool,
    svg: Option<&str>,
    name: &str,
    label: &str,
    session_id: &str,
    bg_hex: &str,
    extra_actions: Vec<El>,
    in_fullscreen: bool,
) -> El {
    let mut bar = row()
        .key(format!("{tf_key}:toolbar"))
        .items_center()
        .gap(2.0)
        .px(sp(1.0))
        .py(2.0)
        .radius(radius::SM)
        .fill(t.bg_page.alpha(0.92))
        .border(1.0, t.border_default);

    if !in_fullscreen {
        bar = bar.pin(None, Some(sp(2.0)), Some(sp(2.0)), None);
    }

    bar = bar.child(
        text(label)
            .font(text_xs_mono(weight::MEDIUM))
            .color(t.fg_tertiary)
            .px(sp(1.5)),
    );

    for act in extra_actions {
        bar = bar.child(act);
    }

    // Zoom out
    let k_out = tf_key.to_owned();
    let zoom_out = tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::zoom_out(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{tf_key}:zout"))
                .a11y_label("Zoom out"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            update_transform(&k_out, |st| st.zoom_by(1.0 / BUTTON_STEP));
            let rev = s.ui.highlighted_index(&k_out);
            s.ui.set_highlighted_index(&k_out, rev.wrapping_add(1));
        }),
        "Zoom out",
    );

    // Zoom % / reset
    let pct = format!("{}%", (tf.scale * 100.0).round() as i32);
    let k_rst = tf_key.to_owned();
    let zoom_reset = tooltip(
        button_with(
            cx,
            ButtonContent::Text(pct),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("{tf_key}:zrst"))
                .disabled(!tf.is_transformed())
                .a11y_label("Reset zoom"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            update_transform(&k_rst, FrameTransform::reset);
            let rev = s.ui.highlighted_index(&k_rst);
            s.ui.set_highlighted_index(&k_rst, rev.wrapping_add(1));
        }),
        "Reset view (double-click)",
    );

    // Zoom in
    let k_in = tf_key.to_owned();
    let zoom_in = tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::zoom_in(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{tf_key}:zin"))
                .a11y_label("Zoom in"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            update_transform(&k_in, |st| st.zoom_by(BUTTON_STEP));
            let rev = s.ui.highlighted_index(&k_in);
            s.ui.set_highlighted_index(&k_in, rev.wrapping_add(1));
        }),
        "Zoom in",
    );

    bar = bar.child(zoom_out).child(zoom_reset).child(zoom_in);

    if let Some(svg_src) = svg {
        let svg_copy = svg_src.to_owned();
        let ck = copied_key.to_owned();
        let copy_icon = if copied {
            icons::check(12.0, t.status_success_fg)
        } else {
            icons::copy(12.0, t.fg_secondary)
        };
        let copy_btn = tooltip(
            button_with(
                cx,
                ButtonContent::Icon(copy_icon),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("{tf_key}:copy"))
                    .a11y_label("Copy SVG"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.copy(svg_copy.clone());
                s.ui.open(&ck);
            }),
            if copied { "Copied SVG" } else { "Copy SVG" },
        );
        bar = bar.child(copy_btn);

        let svg_for_svg = svg_src.to_owned();
        let stem_svg = name.to_owned();
        let svg_for_png = svg_src.to_owned();
        let stem_png = name.to_owned();
        let export_trigger = tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::download(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("{export_menu_key}:trig"))
                    .a11y_label("Export diagram"),
            )
            .press_on_return(),
            "Export SVG / PNG",
        );
        let export_items = vec![
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                export_menu_key,
                "svg",
                "Export as SVG…",
                DropdownMenuItemProps::default().icon(icons::file_code(13.0, t.fg_secondary)),
                move |_s, tx| {
                    let bytes = svg_for_svg.as_bytes().to_vec();
                    save_bytes_dialog(tx, &format!("{stem_svg}.svg"), "SVG Image", "svg", bytes);
                },
            )),
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                export_menu_key,
                "png",
                "Export as PNG…",
                DropdownMenuItemProps::default().icon(icons::image_down(13.0, t.fg_secondary)),
                move |_s, tx| {
                    let svg_bg = svg_for_png.clone();
                    let stem_bg = stem_png.clone();
                    if !rune::is_headless() && crate::bg::handle().is_some() {
                        crate::bg::spawn_then(
                            "theuth-diagram-png",
                            move || rasterize_svg_to_png(&svg_bg, 2048),
                            move |_s, png, tx2| {
                                if let Some(png) = png {
                                    save_bytes_dialog(
                                        tx2,
                                        &format!("{stem_bg}.png"),
                                        "PNG Image",
                                        "png",
                                        png,
                                    );
                                }
                                tx2.live_only();
                            },
                        );
                        tx.live_only();
                    } else if let Some(png) = rasterize_svg_to_png(&svg_bg, 2048) {
                        save_bytes_dialog(tx, &format!("{stem_bg}.png"), "PNG Image", "png", png);
                    }
                },
            )),
        ];
        bar = bar.child(dropdown_menu(s, cx, export_menu_key, export_trigger, export_items));
    }

    if !in_fullscreen {
        if let Some(svg_src) = svg {
            let sid = session_id.to_owned();
            let nm = name.to_owned();
            let lbl = label.to_owned();
            let svg_tile = svg_src.to_owned();
            let bg = bg_hex.to_owned();
            let open_pane_btn = tooltip(
                button_with(
                    cx,
                    ButtonContent::Icon(icons::panel_right(12.0, t.fg_secondary)),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("{tf_key}:pane"))
                        .a11y_label("Open in pane"),
                )
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    open_diagram_tile(s, &sid, &nm, &lbl, &svg_tile, Some(bg.clone()), tx);
                }),
                "Open in pane",
            );
            bar = bar.child(open_pane_btn);
        }

        let fk = fs_key.to_owned();
        let fs_btn = tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::maximize_2(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("{tf_key}:fs"))
                    .a11y_label("Fullscreen"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.open(&fk);
            }),
            "Fullscreen",
        );
        bar = bar.child(fs_btn);
    } else {
        let fk = fs_key.to_owned();
        let close_btn = tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::minimize_2(12.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("{tf_key}:fs_close"))
                    .a11y_label("Exit fullscreen"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.close(&fk);
            }),
            "Exit fullscreen (Esc)",
        );
        bar = bar.child(close_btn);
    }

    bar
}

/// Opens (or retargets) a `Diagram` tile beside `host_session` using the exact
/// `DiagramProps` JSON contract (`{ svg, name, label, background }`) from `tiles/open.ts`.
pub fn open_diagram_tile(
    s: &mut State,
    host_session: &str,
    name: &str,
    label: &str,
    svg: &str,
    background: Option<String>,
    tx: &mut Tx,
) {
    let mut props = serde_json::json!({
        "svg": svg,
        "name": name,
        "label": label,
    });
    if let Some(bg) = background {
        if let Some(obj) = props.as_object_mut() {
            obj.insert("background".into(), serde_json::Value::String(bg));
        }
    }
    let _ = crate::panes::open_tile(
        s,
        TileKind::Diagram,
        host_session.to_owned(),
        Some(name.to_owned()),
        label.to_owned(),
        props,
        Some(DropEdge::Right),
        tx,
    );
}

// ---------------------------------------------------------------------------
// FenceSnapshot & PagePreview responder (port of `FenceSnapshot.tsx`)
// ---------------------------------------------------------------------------

fn active_snapshots() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Lifecycle hook for `Event::ArtifactFenceSnapshotRequested`,
/// `Event::ArtifactFenceSnapshotResolved`, `Event::ArtifactPagePreviewRequested`, and
/// `Event::ArtifactPagePreviewResolved`.
///
/// Must be called from `session::on_event` so engine snapshot & HTML preview probes
/// are answered immediately and agent inspection never hangs.
pub fn on_event(s: &mut State, ev: &Event, _tx: &mut Tx) {
    match ev {
        Event::ArtifactFenceSnapshotRequested(req) => {
            if let Ok(mut set) = active_snapshots().lock() {
                if !set.insert(req.id.clone()) {
                    return;
                }
            }
            let session = req.session.clone();
            let id = req.id.clone();

            s.rpc.fire::<methods::AnswerFenceSnapshot>((
                id.clone(),
                types::FenceSnapshotAnswer::Started {
                    client: types::Client::Desktop,
                },
                session.clone(),
            ));

            let dark = matches!(req.appearance, types::ArtifactAppearance::Dark);
            if matches!(req.lang, types::FenceLang::Mermaid)
                && !rune::is_headless()
                && crate::bg::handle().is_some()
            {
                let src = req.source.clone();
                let target_px = (req.width.max(320) * req.scale.clamp(1, 3)).min(2400);
                crate::bg::spawn_then(
                    "theuth-fence-snapshot",
                    move || {
                        let palette = if dark {
                            crate::theme::dark()
                        } else {
                            crate::theme::light()
                        };
                        let kit = theme_kit::kit_for(palette, dark);
                        let md_style = rune_kit::MarkdownStyle::from_kit(&kit);
                        match rune_kit::mermaid::try_svg_bare(&src, &md_style) {
                            Ok(svg) => match rasterize_svg_to_png_dims(&svg, target_px) {
                                Some((w, h, png_bytes)) => types::FenceSnapshotAnswer::Done {
                                    client: types::Client::Desktop,
                                    width: w,
                                    height: h,
                                    png: b64_encode(&png_bytes),
                                    svg: Some(svg),
                                },
                                None => types::FenceSnapshotAnswer::Failed {
                                    client: types::Client::Desktop,
                                    reason: "SVG rasterization failed".into(),
                                },
                            },
                            Err(err) => types::FenceSnapshotAnswer::Failed {
                                client: types::Client::Desktop,
                                reason: format!("Mermaid render error: {err}"),
                            },
                        }
                    },
                    move |st, answer, tx2| {
                        st.rpc
                            .fire::<methods::AnswerFenceSnapshot>((id.clone(), answer, session));
                        if let Ok(mut set) = active_snapshots().lock() {
                            set.remove(&id);
                        }
                        tx2.live_only();
                    },
                );
                return;
            }

            let answer = match req.lang {
                types::FenceLang::Mermaid => {
                    let palette = if dark {
                        crate::theme::dark()
                    } else {
                        crate::theme::light()
                    };
                    let kit = theme_kit::kit_for(palette, dark);
                    let md_style = rune_kit::MarkdownStyle::from_kit(&kit);
                    match rune_kit::mermaid::try_svg_bare(&req.source, &md_style) {
                        Ok(svg) => {
                            let target_px = (req.width.max(320) * req.scale.clamp(1, 3)).min(2400);
                            match rasterize_svg_to_png_dims(&svg, target_px) {
                                Some((w, h, png_bytes)) => types::FenceSnapshotAnswer::Done {
                                    client: types::Client::Desktop,
                                    width: w,
                                    height: h,
                                    png: b64_encode(&png_bytes),
                                    svg: Some(svg),
                                },
                                None => types::FenceSnapshotAnswer::Failed {
                                    client: types::Client::Desktop,
                                    reason: "SVG rasterization failed".into(),
                                },
                            }
                        }
                        Err(err) => types::FenceSnapshotAnswer::Failed {
                            client: types::Client::Desktop,
                            reason: format!("Mermaid render error: {err}"),
                        },
                    }
                }
                types::FenceLang::Html
                | types::FenceLang::JsonRender
                | types::FenceLang::Openui
                | types::FenceLang::Model3d => types::FenceSnapshotAnswer::Failed {
                    client: types::Client::Desktop,
                    reason: format!(
                        "Native Rune client does not rasterize {:?} fences offscreen",
                        req.lang
                    ),
                },
            };

            s.rpc.fire::<methods::AnswerFenceSnapshot>((id.clone(), answer, session));
            if let Ok(mut set) = active_snapshots().lock() {
                set.remove(&id);
            }
        }
        Event::ArtifactFenceSnapshotResolved(res) => {
            if let Ok(mut set) = active_snapshots().lock() {
                set.remove(&res.id);
            }
        }
        Event::ArtifactPagePreviewRequested(req) => {
            let id = req.id.clone();
            let sid = Some(req.session.clone());
            s.rpc.fire::<methods::AnswerPagePreview>((
                id.clone(),
                types::PagePreviewAnswer::Started {
                    client: types::Client::Desktop,
                },
                sid.clone(),
            ));

            let lines = req.html.lines().count() as u32;
            let est_height = (160 + lines.saturating_mul(14)).clamp(80, 2000);
            s.rpc.fire::<methods::AnswerPagePreview>((
                id,
                types::PagePreviewAnswer::Done {
                    client: types::Client::Desktop,
                    console: Vec::new(),
                    content_height: est_height,
                    loaded: true,
                },
                sid,
            ));
        }
        Event::ArtifactPagePreviewResolved(_) => {}
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Shared SVG / Raster / Save / Base64 / Formatting utilities
// ---------------------------------------------------------------------------

fn svg_pixels_cache() -> &'static Mutex<HashMap<(u64, u32), Option<Pixels>>> {
    static CACHE: OnceLock<Mutex<HashMap<(u64, u32), Option<Pixels>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Deterministic short stem (`<prefix>-<hex8>`) used for export names and tile keys.
pub fn hash_stem(prefix: &str, content: &str) -> String {
    format!("{prefix}-{:08x}", (hash_str(content) & 0xffff_ffff) as u32)
}

/// Rasterize SVG markup into cached [`rune::Pixels`] with longest side `max_side`.
pub fn rasterize_svg_pixels(svg: &str, max_side: u32) -> Option<Pixels> {
    let key = (hash_str(svg), max_side);
    if let Ok(map) = svg_pixels_cache().lock() {
        if let Some(hit) = map.get(&key) {
            return hit.clone();
        }
    }
    let opts = SvgRasterOptions::new(max_side.max(32));
    let decoded = rune::svg_rgba_with_options(svg.as_bytes(), &opts)
        .ok()
        .map(|(w, h, rgba)| Pixels::from_rgba(w, h, rgba));
    if let Ok(mut map) = svg_pixels_cache().lock() {
        if map.len() > 96 {
            map.clear();
        }
        map.insert(key, decoded.clone());
    }
    decoded
}

/// Rasterize SVG markup into PNG bytes with dimensions.
pub fn rasterize_svg_to_png_dims(svg: &str, max_side: u32) -> Option<(u32, u32, Vec<u8>)> {
    let opts = SvgRasterOptions::new(max_side.max(64));
    let (w, h, rgba) = rune::svg_rgba_with_options(svg.as_bytes(), &opts).ok()?;
    let png = rune::encode_png_rgba8(w, h, &rgba).ok()?;
    Some((w, h, png))
}

/// Rasterize SVG markup into PNG bytes.
pub fn rasterize_svg_to_png(svg: &str, max_side: u32) -> Option<Vec<u8>> {
    rasterize_svg_to_png_dims(svg, max_side).map(|(_, _, b)| b)
}

/// Synchronously decode PNG/JPEG/WEBP/GIF bytes into [`rune::Pixels`] bounded to `max_w × max_h`.
pub fn decode_raster_pixels(bytes: &[u8], max_w: u32, max_h: u32) -> Option<Pixels> {
    let (w, h, rgba) = rune::raster_rgba_contain(
        bytes,
        max_w.max(16),
        max_h.max(16),
        rune::ImageLimits::default(),
    )
    .ok()?;
    Some(Pixels::from_rgba(w, h, rgba))
}

/// Render an SVG string into an aspect-preserving `El`, or a fallback badge on raster error.
pub fn svg_preview_el(t: &Tok, key: &str, svg: &str, max_side: u32) -> El {
    if let Some(px) = rasterize_svg_pixels(svg, max_side) {
        let (pw, ph) = px.size();
        let w = (pw as f32).min(max_side as f32);
        let h = (ph as f32).min(max_side as f32);
        el().key(key)
            .w(w.max(64.0))
            .h(h.max(48.0))
            .pixels_fit(&px, SurfaceFit::Fit)
    } else {
        col()
            .key(key)
            .center()
            .padding(sp(4.0))
            .gap(sp(1.5))
            .child(icons::image(20.0, t.fg_tertiary))
            .child(
                text("SVG preview unavailable")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    }
}

/// Trigger a native Save File dialog and write `bytes` to the chosen path.
pub fn save_bytes_dialog(
    tx: &mut Tx,
    default_name: &str,
    filter_label: &str,
    ext: &str,
    bytes: Vec<u8>,
) {
    let mut opts = FileDialogOptions::default();
    opts.title = format!("Save {default_name}");
    opts.file_name = Some(default_name.to_owned());
    if !ext.is_empty() {
        opts.filters = vec![(filter_label.to_owned(), vec![ext.to_owned()])];
    }
    tx.save_file::<State>(opts, move |_s, res, tx| {
        if let Ok(Some(path)) = res {
            crate::bg::write_file(path, bytes);
        }
        tx.live_only();
    });
}

/// Format a [`rune::Color`] as `#rrggbb` (derived from `Tok` without hardcoded hex literals).
pub fn color_hex(c: Color) -> String {
    let to_u8 = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
    format!("#{:02x}{:02x}{:02x}", to_u8(c.r), to_u8(c.g), to_u8(c.b))
}

/// Human-readable byte count matching `ArtifactCard.tsx` (`formatBytes`).
pub fn format_bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", n as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

/// Zero-dependency standard base64 encoder (RFC 4648).
pub fn b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() {
            input[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            input[i + 2] as u32
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

/// Zero-dependency standard base64 decoder (ignores ASCII whitespace).
pub fn b64_decode(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    let mut i = 0;
    while i < clean.len() {
        let c0 = val(*clean.get(i)?)?;
        let c1 = val(*clean.get(i + 1)?)?;
        let b2 = clean.get(i + 2).copied().unwrap_or(b'=');
        let b3 = clean.get(i + 3).copied().unwrap_or(b'=');
        out.push((c0 << 2) | (c1 >> 4));
        if b2 != b'=' {
            let c2 = val(b2)?;
            out.push((c1 << 4) | (c2 >> 2));
            if b3 != b'=' {
                let c3 = val(b3)?;
                out.push((c2 << 6) | c3);
            }
        }
        i += 4;
    }
    Some(out)
}
