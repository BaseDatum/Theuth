//! Port of `crates/desktop/ui/src/components/chat/TypstBlock.tsx` and
//! `crates/desktop/ui/src/components/typst/{TypstDocPane,TypstPage,TypstThumb,PageStrip,Present,PresentButton,rpc}.tsx`.
//!
//! Compiles Typst fences via `TypstCompile` and `.typ` artifacts via `TypstDocOpen`,
//! rendering multi-page SVG output with `PageStrip` thumbnails, page navigation (`1 / N`),
//! zoom controls, Preview/Source toggle, PDF/PNG/SVG export, fullscreen `Present` slide
//! mode with presenter notes, and diagnostic error cards.
//!
//! Owned by lane `session-artifacts`.

#![allow(dead_code)]

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use std::path::Path;

use rune::{
    Color, Cursor, Cx, El, FileDialogOptions, Key, KeyEvent, ScrollSpec, SurfaceFit, Tx,
    col, el, row, spacer, text,
};

use crate::app::State;
use crate::icons;
use crate::session::diagram_frame::{color_hex, hash_stem, open_diagram_tile};
use crate::theme::{Tok, radius, sp, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::typst_doc::preview::{
    RasterLookup, export_svg_to_png_async, request_svg_pixels, view_live_typst_pane,
    write_bytes_async,
};
use crate::typst_doc::session::DocTarget;
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogProps,
    DropdownEntry, DropdownMenuItemProps, badge, button_with, dialog_with, dropdown_menu,
    dropdown_menu_item, tooltip,
};
use crate::wire::{methods, types};

const ZOOM_MIN: f32 = 0.5;
const ZOOM_MAX: f32 = 3.0;
const ZOOM_STEP: f32 = 0.25;

#[derive(Clone, Debug)]
enum CompileState {
    Pending,
    Ready {
        output: types::CompileOutput,
        doc_session: Option<String>,
        source: String,
        version: Option<u32>,
    },
    Failed(String),
}

fn compile_cache() -> &'static Mutex<HashMap<String, CompileState>> {
    static MAP: OnceLock<Mutex<HashMap<String, CompileState>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn zoom_store() -> &'static Mutex<HashMap<String, f32>> {
    static MAP: OnceLock<Mutex<HashMap<String, f32>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_zoom(key: &str) -> f32 {
    zoom_store()
        .lock()
        .ok()
        .and_then(|m| m.get(key).copied())
        .unwrap_or(1.0)
}

fn set_zoom(key: &str, v: f32) {
    if let Ok(mut m) = zoom_store().lock() {
        m.insert(key.to_owned(), v.clamp(ZOOM_MIN, ZOOM_MAX));
    }
}

fn build_typst_theme(t: &Tok, dark: bool) -> types::Theme {
    types::Theme {
        accent: color_hex(t.fg_accent),
        appearance: if dark {
            types::TypstAppearance::Dark
        } else {
            types::TypstAppearance::Light
        },
        bg: color_hex(t.bg_page),
        fg: color_hex(t.fg_primary),
        font: Some("Inter, system-ui, sans-serif".into()),
        mono_font: Some("ui-monospace, monospace".into()),
        muted: color_hex(t.fg_tertiary),
        size_pt: Some(11.0),
    }
}

fn ensure_compiled_fence(s: &State, cache_key: &str, rev_key: &str, source: &str, t: &Tok, dark: bool) -> CompileState {
    if let Ok(map) = compile_cache().lock() {
        if let Some(st) = map.get(cache_key) {
            return st.clone();
        }
    }
    if let Ok(mut map) = compile_cache().lock() {
        if map.len() > 128 {
            map.clear();
        }
        map.insert(cache_key.to_owned(), CompileState::Pending);
    }

    let ck = cache_key.to_owned();
    let rk = rev_key.to_owned();
    let src_owned = source.to_owned();
    let theme = build_typst_theme(t, dark);

    s.rpc.call::<methods::TypstCompile>(
        (source.to_owned(), types::Layout::Inline, Some(theme), None, None),
        move |st, res, _tx| {
            let next = match res {
                Ok(output) => CompileState::Ready {
                    output,
                    doc_session: None,
                    source: src_owned,
                    version: None,
                },
                Err(err) => CompileState::Failed(err.message),
            };
            if let Ok(mut map) = compile_cache().lock() {
                map.insert(ck, next);
            }
            let rev = st.ui.highlighted_index(&rk);
            st.ui.set_highlighted_index(&rk, rev.wrapping_add(1));
        },
    );

    CompileState::Pending
}

fn ensure_opened_doc(
    s: &State,
    cache_key: &str,
    rev_key: &str,
    artifact_id: &str,
    t: &Tok,
    dark: bool,
) -> CompileState {
    if let Ok(map) = compile_cache().lock() {
        if let Some(st) = map.get(cache_key) {
            return st.clone();
        }
    }
    if let Ok(mut map) = compile_cache().lock() {
        if map.len() > 128 {
            map.clear();
        }
        map.insert(cache_key.to_owned(), CompileState::Pending);
    }

    let ck = cache_key.to_owned();
    let rk = rev_key.to_owned();
    let theme = build_typst_theme(t, dark);

    s.rpc.call::<methods::TypstDocOpen>(
        (artifact_id.to_owned(), Some(theme)),
        move |st, res, _tx| {
            let next = match res {
                Ok(opened) => CompileState::Ready {
                    output: opened.output,
                    doc_session: Some(opened.session),
                    source: opened.source,
                    version: Some(opened.version),
                },
                Err(err) => CompileState::Failed(err.message),
            };
            if let Ok(mut map) = compile_cache().lock() {
                map.insert(ck, next);
            }
            let rev = st.ui.highlighted_index(&rk);
            st.ui.set_highlighted_index(&rk, rev.wrapping_add(1));
        },
    );

    CompileState::Pending
}

fn invalidate_compile(cache_key: &str) {
    if let Ok(mut map) = compile_cache().lock() {
        map.remove(cache_key);
    }
}

/// Frozen seam (`CONTRACT.md`): inline Typst fence block inside the chat transcript.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    session_id: &str,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return render_compiling_card(t, key, "Waiting for Typst source…", 0, false);
    }

    let mode_tag = if dark { "d" } else { "l" };
    let cache_key = format!("fence:{mode_tag}:{}", hash_stem("typ", trimmed));
    let rev_key = format!("typ:rev:{key}");
    let _rev = s.ui.highlighted_index(&rev_key);
    let state = ensure_compiled_fence(s, &cache_key, &rev_key, trimmed, t, dark);

    render_typst_view(
        s,
        cx,
        t,
        key,
        &cache_key,
        &rev_key,
        "Typst",
        None,
        trimmed,
        session_id,
        state,
        false,
    )
}

/// Full-pane live Typst document editor + paged preview (`TypstDocPane.tsx`) used by
/// `artifact_panel.rs` and artifact tiles for `.typ` artifacts.
pub fn view_doc_pane(
    s: &State,
    cx: &mut Cx<State>,
    artifact_id: &str,
    title: &str,
    session_id: &str,
) -> El {
    view_doc_pane_with_version(s, cx, artifact_id, title, None, session_id)
}

/// Live Typst document editor + paged preview with an explicit artifact version hint.
pub fn view_doc_pane_with_version(
    s: &State,
    cx: &mut Cx<State>,
    artifact_id: &str,
    title: &str,
    version: Option<u32>,
    session_id: &str,
) -> El {
    let key = format!("typdoc:{artifact_id}");
    view_live_typst_pane(
        s,
        cx,
        &key,
        DocTarget::Artifact(artifact_id.to_owned()),
        title,
        version,
        (!session_id.is_empty()).then_some(session_id),
        true,
    )
}

/// Live Typst document editor + paged preview for a `.typ` file on disk (used when a
/// `.typ` file is opened in a File tile or via `show_file`).
pub fn view_file_doc_pane(
    s: &State,
    cx: &mut Cx<State>,
    path: &Path,
    title: &str,
    session_id: Option<&str>,
) -> El {
    let key = format!("typfile:{}", path.display());
    let display_title = if !title.is_empty() {
        title.to_owned()
    } else {
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("document.typ")
            .to_owned()
    };
    view_live_typst_pane(
        s,
        cx,
        &key,
        DocTarget::Path(path.to_path_buf()),
        &display_title,
        None,
        session_id,
        true,
    )
}

/// Compact first-page thumbnail for `ArtifactCard` (`TypstThumb.tsx`, 56×72 slot).
///
/// Uses the off-thread SVG rasterization cache so artifact cards in chat never block the UI thread.
pub fn typst_thumb(s: &State, cx: &mut Cx<State>, artifact_id: &str) -> Option<El> {
    let t = tok(cx);
    let dark = cx.system_dark();
    let mode_tag = if dark { "d" } else { "l" };
    let cache_key = format!("doc:{mode_tag}:{artifact_id}");
    let rev_key = format!("typ:thumb:{artifact_id}");
    let _rev = s.ui.highlighted_index(&rev_key);
    let st = ensure_opened_doc(s, &cache_key, &rev_key, artifact_id, t, dark);
    if let CompileState::Ready { output, .. } = st {
        if let Some(first) = output.pages.first() {
            let slot = format!("typthumb:{artifact_id}");
            match request_svg_pixels(Some(&slot), &first.svg, 144) {
                RasterLookup::Ready(px) | RasterLookup::Stale(px) => {
                    return Some(
                        el().key(format!("typ:thumbimg:{artifact_id}"))
                            .w_full()
                            .h_full()
                            .fill(Color::WHITE)
                            .pixels_fit(&px, SurfaceFit::Fill),
                    );
                }
                RasterLookup::Pending | RasterLookup::Failed(_) => {}
            }
        }
    }
    None
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

#[allow(clippy::too_many_arguments)]
fn render_typst_view(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    key: &str,
    cache_key: &str,
    rev_key: &str,
    title: &str,
    artifact_id: Option<&str>,
    fallback_source: &str,
    session_id: &str,
    state: CompileState,
    fill: bool,
) -> El {
    match state {
        CompileState::Pending => {
            let line_count = fallback_source.lines().count();
            render_compiling_card(t, key, "Compiling Typst…", line_count, fill)
        }
        CompileState::Failed(err_msg) => render_rpc_error_card(
            s,
            cx,
            t,
            key,
            cache_key,
            rev_key,
            fallback_source,
            &err_msg,
            fill,
        ),
        CompileState::Ready {
            output,
            doc_session,
            source,
            version,
        } => {
            let src_text = if source.is_empty() {
                fallback_source.to_owned()
            } else {
                source
            };
            if !output.ok || output.pages.is_empty() {
                return render_diagnostics_card(
                    s,
                    cx,
                    t,
                    key,
                    cache_key,
                    rev_key,
                    &src_text,
                    &output.diagnostics,
                    fill,
                );
            }

            let page_key = format!("typ:page:{key}");
            let src_toggle_key = format!("typ:src:{key}");
            let strip_toggle_key = format!("typ:strip:{key}");
            let present_key = format!("typ:present:{key}");
            let zoom_key = format!("typ:zoom:{key}");
            let copied_key = format!("typ:copied:{key}");
            let export_key = format!("typ:export:{key}");

            let page_count = output.pages.len();
            let current_idx = s.ui.highlighted_index(&page_key).min(page_count.saturating_sub(1));
            let show_source = s.ui.is_open(&src_toggle_key);
            let show_strip = page_count > 1 && (fill || s.ui.is_open(&strip_toggle_key));
            let present_open = s.ui.is_open(&present_key);
            let zoom = get_zoom(&zoom_key);
            let copied = s.ui.is_open(&copied_key);

            let current_page = &output.pages[current_idx];

            // Toolbar
            let toolbar = build_toolbar(
                s,
                cx,
                t,
                key,
                cache_key,
                rev_key,
                title,
                version,
                output.slides,
                output.millis,
                page_count,
                current_idx,
                zoom,
                show_source,
                show_strip,
                copied,
                &page_key,
                &src_toggle_key,
                &strip_toggle_key,
                &present_key,
                &zoom_key,
                &copied_key,
                &export_key,
                &src_text,
                current_page,
                doc_session.as_deref(),
                artifact_id,
                session_id,
            );

            // Warning banner (non-fatal diagnostics)
            let warn_banner = if !output.diagnostics.is_empty() {
                Some(
                    row()
                        .key(format!("typ:warn:{key}"))
                        .w_full()
                        .items_center()
                        .gap(sp(2.0))
                        .px(sp(3.0))
                        .py(sp(1.5))
                        .fill(t.status_warning_bg)
                        .border_sides([0.0, 0.0, 1.0, 0.0], t.status_warning_border)
                        .child(icons::alert_triangle(12.0, t.status_warning_fg))
                        .child(
                            text(format!(
                                "{} warning{}: {}",
                                output.diagnostics.len(),
                                if output.diagnostics.len() == 1 { "" } else { "s" },
                                output.diagnostics[0].message
                            ))
                            .font(text_xs(weight::NORMAL))
                            .color(t.status_warning_fg)
                            .truncate(),
                        ),
                )
            } else {
                None
            };

            // Main body: Source OR Page view (+ PageStrip)
            let dark = cx.system_dark();
            let body_version = (
                (
                    cache_key,
                    version,
                    dark,
                    fill,
                    show_source,
                    show_strip,
                    current_idx,
                    crate::typst_doc::preview::raster_revision(),
                ),
                (
                    page_count,
                    zoom.to_bits(),
                    hash_str(&src_text),
                    src_text.len(),
                    hash_str(&current_page.svg),
                    current_page.svg.len(),
                    output.diagnostics.len(),
                ),
            );
            let body = rune::memo(format!("typ:body:{key}"), body_version, || {
                if show_source {
                    render_source_pane(t, key, &src_text, &output.diagnostics, fill)
                } else {
                    let page_el = render_page_stage(t, key, current_page, zoom, fill);
                    if show_strip {
                        let page_el = page_el.key(format!("typ:stage:{key}"));
                        let strip = render_page_strip(
                            cx,
                            t,
                            key,
                            &page_key,
                            &output.pages,
                            current_idx,
                            fill,
                        );
                        if fill {
                            row()
                                .w_full()
                                .grow(1.0)
                                .min_h(0.0)
                                .min_w(0.0)
                                .child(strip)
                                .child(page_el)
                        } else {
                            col()
                                .w_full()
                                .min_w(0.0)
                                .child(page_el)
                                .child(strip)
                        }
                    } else {
                        page_el
                    }
                }
            });

            let mut card = col()
                .key(format!("typ:card:{key}"))
                .w_full()
                .min_w(0.0)
                .clip_soft(0.0)
                .child(toolbar);

            if let Some(wb) = warn_banner {
                card = card.child(wb);
            }
            card = card.child(body);

            if fill {
                card = card.h_full().grow(1.0).fill(t.bg_page);
            } else {
                card = card
                    .my(sp(2.0))
                    .radius(radius::MD)
                    .clip_rounded(radius::MD)
                    .border(1.0, t.border_default)
                    .fill(t.bg_layer_1);
            }

            if present_open {
                let present_modal = render_present_modal(
                    s,
                    cx,
                    t,
                    key,
                    &present_key,
                    &page_key,
                    &output,
                    current_idx,
                );
                col().w_full().min_w(0.0).child(card).child(present_modal)
            } else {
                card
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_toolbar(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    cache_key: &str,
    rev_key: &str,
    title: &str,
    version: Option<u32>,
    is_slides: bool,
    millis: u32,
    page_count: usize,
    current_idx: usize,
    zoom: f32,
    show_source: bool,
    show_strip: bool,
    copied: bool,
    page_key: &str,
    src_toggle_key: &str,
    strip_toggle_key: &str,
    present_key: &str,
    zoom_key: &str,
    copied_key: &str,
    export_key: &str,
    source: &str,
    current_page: &types::Page,
    doc_session: Option<&str>,
    artifact_id: Option<&str>,
    session_id: &str,
) -> El {
    let mut bar = row()
        .key(format!("typ:bar:{key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(1.5))
        .px(sp(2.5))
        .py(sp(1.5))
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    // Kind icon + title + version + slides badge
    bar = bar
        .child(if is_slides {
            icons::presentation(13.0, t.fg_accent)
        } else {
            icons::file_text(13.0, t.fg_secondary)
        })
        .child(
            text(title)
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate(),
        );

    if let Some(v) = version {
        bar = bar.child(badge(cx, format!("v{v}"), BadgeVariant::Secondary));
    }
    if is_slides {
        bar = bar.child(badge(cx, "Slides", BadgeVariant::Outline));
    }
    bar = bar.child(
        text(format!("{millis} ms"))
            .font(text_px(10.0, 14.0, weight::NORMAL))
            .color(t.fg_tertiary),
    );

    bar = bar.child(spacer());

    // Multi-page navigation (`◀ 1 / N ▶`)
    if page_count > 1 && !show_source {
        let pk_prev = page_key.to_owned();
        let pk_next = page_key.to_owned();
        let prev_btn = button_with(
            cx,
            ButtonContent::Icon(icons::chevron_left(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("typ:prev:{key}"))
                .disabled(current_idx == 0)
                .a11y_label("Previous page"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let cur = s.ui.highlighted_index(&pk_prev);
            s.ui.set_highlighted_index(&pk_prev, cur.saturating_sub(1));
        });

        let next_btn = button_with(
            cx,
            ButtonContent::Icon(icons::chevron_right(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("typ:next:{key}"))
                .disabled(current_idx + 1 >= page_count)
                .a11y_label("Next page"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let cur = s.ui.highlighted_index(&pk_next);
            s.ui.set_highlighted_index(&pk_next, (cur + 1).min(page_count.saturating_sub(1)));
        });

        let sk = strip_toggle_key.to_owned();
        let strip_btn = tooltip(
            button_with(
                cx,
                ButtonContent::Icon(icons::columns_2(12.0, t.fg_secondary)),
                ButtonProps::new(
                    if show_strip {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    },
                    ButtonSize::IconXs,
                )
                .key(format!("typ:stripbtn:{key}"))
                .a11y_label("Toggle page thumbnails"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.toggle(&sk);
            }),
            "Toggle page strip",
        );

        bar = bar
            .child(prev_btn)
            .child(
                text(format!("{} / {}", current_idx + 1, page_count))
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(next_btn)
            .child(strip_btn);
    }

    // Zoom controls when showing rendered pages
    if !show_source {
        let zk_out = zoom_key.to_owned();
        let rk_out = rev_key.to_owned();
        let zk_rst = zoom_key.to_owned();
        let rk_rst = rev_key.to_owned();
        let zk_in = zoom_key.to_owned();
        let rk_in = rev_key.to_owned();

        bar = bar
            .child(tooltip(
                button_with(
                    cx,
                    ButtonContent::Icon(icons::zoom_out(12.0, t.fg_secondary)),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("typ:zout:{key}"))
                        .disabled(zoom <= ZOOM_MIN + 0.01)
                        .a11y_label("Zoom out"),
                )
                .press_on_return()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    set_zoom(&zk_out, get_zoom(&zk_out) - ZOOM_STEP);
                    let rev = s.ui.highlighted_index(&rk_out);
                    s.ui.set_highlighted_index(&rk_out, rev.wrapping_add(1));
                }),
                "Zoom out",
            ))
            .child(
                button_with(
                    cx,
                    ButtonContent::Text(format!("{}%", (zoom * 100.0).round() as i32)),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("typ:zrst:{key}"))
                        .disabled((zoom - 1.0).abs() < 0.01)
                        .a11y_label("Reset zoom"),
                )
                .press_on_return()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    set_zoom(&zk_rst, 1.0);
                    let rev = s.ui.highlighted_index(&rk_rst);
                    s.ui.set_highlighted_index(&rk_rst, rev.wrapping_add(1));
                }),
            )
            .child(tooltip(
                button_with(
                    cx,
                    ButtonContent::Icon(icons::zoom_in(12.0, t.fg_secondary)),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("typ:zin:{key}"))
                        .disabled(zoom >= ZOOM_MAX - 0.01)
                        .a11y_label("Zoom in"),
                )
                .press_on_return()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    set_zoom(&zk_in, get_zoom(&zk_in) + ZOOM_STEP);
                    let rev = s.ui.highlighted_index(&rk_in);
                    s.ui.set_highlighted_index(&rk_in, rev.wrapping_add(1));
                }),
                "Zoom in",
            ));
    }

    // Preview / Source toggle
    let stk = src_toggle_key.to_owned();
    bar = bar.child(
        button_with(
            cx,
            ButtonContent::Text(if show_source {
                "Preview".into()
            } else {
                "Source".into()
            }),
            ButtonProps::new(
                if show_source {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
                ButtonSize::Xs,
            )
            .key(format!("typ:srcbtn:{key}")),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(&stk);
        }),
    );

    // Present button (for slide decks or multi-page docs)
    if is_slides || page_count > 1 {
        let prk = present_key.to_owned();
        bar = bar.child(tooltip(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::presentation(12.0, t.fg_primary),
                    text: "Present".into(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("typ:presentbtn:{key}"))
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.open(&prk);
            }),
            "Present slides fullscreen",
        ));
    }

    // Copy source
    let src_copy = source.to_owned();
    let ck = copied_key.to_owned();
    bar = bar.child(tooltip(
        button_with(
            cx,
            ButtonContent::Icon(if copied {
                icons::check(12.0, t.status_success_fg)
            } else {
                icons::copy(12.0, t.fg_secondary)
            }),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("typ:copy:{key}"))
                .a11y_label("Copy Typst source"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.copy(src_copy.clone());
            s.ui.open(&ck);
        }),
        if copied { "Copied" } else { "Copy source" },
    ));

    // Export dropdown (SVG page, PNG page, PDF via engine TypstExport)
    let stem = hash_stem("typst", source);
    let svg_export = current_page.svg.clone();
    let png_export = current_page.svg.clone();
    let stem_svg = stem.clone();
    let stem_png = stem.clone();
    let page_num = current_idx + 1;
    let doc_sess_pdf = doc_session.map(str::to_owned);
    let art_id_pdf = artifact_id.map(str::to_owned);

    let export_trigger = tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::download(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{export_key}:trig"))
                .a11y_label("Export Typst"),
        )
        .press_on_return(),
        "Export",
    );
    let mut export_items = vec![
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            export_key,
            "svg",
            format!("Export page {page_num} as SVG…"),
            DropdownMenuItemProps::default().icon(icons::file_code(13.0, t.fg_secondary)),
            move |_s, tx| {
                let default_name = format!("{stem_svg}-p{page_num}.svg");
                let mut opts = FileDialogOptions::default();
                opts.title = format!("Save {default_name}");
                opts.file_name = Some(default_name);
                opts.filters = vec![("SVG Image".to_owned(), vec!["svg".to_owned()])];
                let bytes = svg_export.as_bytes().to_vec();
                tx.save_file::<State>(opts, move |_s, res, _tx| {
                    if let Ok(Some(path)) = res {
                        write_bytes_async(path, bytes, |_| {});
                    }
                });
            },
        )),
        DropdownEntry::Item(dropdown_menu_item(
            cx,
            export_key,
            "png",
            format!("Export page {page_num} as PNG…"),
            DropdownMenuItemProps::default().icon(icons::image_down(13.0, t.fg_secondary)),
            move |_s, tx| {
                let default_name = format!("{stem_png}-p{page_num}.png");
                let mut opts = FileDialogOptions::default();
                opts.title = format!("Save {default_name}");
                opts.file_name = Some(default_name);
                opts.filters = vec![("PNG Image".to_owned(), vec!["png".to_owned()])];
                let svg_src = png_export.clone();
                tx.save_file::<State>(opts, move |_s, res, tx2| {
                    if let Ok(Some(path)) = res {
                        export_svg_to_png_async(svg_src, 2400, path, |_| {});
                    }
                    tx2.live_only();
                });
                tx.live_only();
            },
        )),
    ];
    if doc_sess_pdf.is_some() || art_id_pdf.is_some() {
        export_items.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            export_key,
            "pdf",
            "Export PDF artifact",
            DropdownMenuItemProps::default().icon(icons::file_text(13.0, t.fg_secondary)),
            move |s, _tx| {
                s.rpc.fire::<methods::TypstExport>((
                    doc_sess_pdf.clone(),
                    art_id_pdf.clone(),
                    types::TypstExportFormat::Pdf,
                    None,
                    None,
                ));
            },
        )));
    }
    bar = bar.child(dropdown_menu(s, cx, export_key, export_trigger, export_items));

    // Open current page in Diagram pane
    let sid = session_id.to_owned();
    let page_svg = current_page.svg.clone();
    let page_label = format!("{title} (p.{page_num})");
    let bg_hex = color_hex(t.bg_page);
    bar = bar.child(tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::panel_right(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("typ:pane:{key}"))
                .a11y_label("Open in pane"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            open_diagram_tile(
                s,
                &sid,
                &format!("{stem}-p{page_num}"),
                &page_label,
                &page_svg,
                Some(bg_hex.clone()),
                tx,
            );
        }),
        "Open in pane",
    ));

    // Recompile button
    let ck_re = cache_key.to_owned();
    let rk_re = rev_key.to_owned();
    bar = bar.child(tooltip(
        button_with(
            cx,
            ButtonContent::Icon(icons::refresh_cw(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("typ:recompile:{key}"))
                .a11y_label("Recompile Typst"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            invalidate_compile(&ck_re);
            let rev = s.ui.highlighted_index(&rk_re);
            s.ui.set_highlighted_index(&rk_re, rev.wrapping_add(1));
        }),
        "Recompile",
    ));

    bar
}

fn render_page_stage(
    t: &Tok,
    key: &str,
    page: &types::Page,
    zoom: f32,
    fill: bool,
) -> El {
    // Convert Typst points (72 pt/in) to CSS px (~1.333x) scaled by zoom.
    let base_w = ((page.width_pt as f32) * 1.25).clamp(240.0, 960.0);
    let base_h = ((page.height_pt as f32) * 1.25).clamp(120.0, 1280.0);
    let draw_w = (base_w * zoom).clamp(160.0, 1800.0);
    let draw_h = (base_h * zoom).clamp(90.0, 2200.0);
    let raster_side = (draw_w.max(draw_h) * 1.5).clamp(480.0, 2048.0) as u32;

    let slot = format!("typcard:{key}:{}", page.index);
    let page_surface = match request_svg_pixels(Some(&slot), &page.svg, raster_side) {
        RasterLookup::Ready(px) | RasterLookup::Stale(px) => el()
            .key(format!("typ:pgimg:{key}:{}", page.index))
            .w(draw_w)
            .h(draw_h)
            .radius(radius::SM)
            .clip_rounded(radius::SM)
            .border(1.0, t.border_subtle)
            .fill(t.bg_page)
            .pixels_fit(&px, SurfaceFit::Fit),
        RasterLookup::Pending => col()
            .key(format!("typ:pgfb:{key}:{}", page.index))
            .w(draw_w)
            .h(draw_h.min(240.0))
            .center()
            .gap(sp(1.5))
            .radius(radius::SM)
            .border(1.0, t.border_subtle)
            .fill(t.bg_page)
            .child(icons::loader_2(18.0, t.fg_tertiary))
            .child(
                text(format!("Rendering page {}…", page.index + 1))
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
        RasterLookup::Failed(_) => col()
            .key(format!("typ:pgfb:{key}:{}", page.index))
            .w(draw_w)
            .h(draw_h.min(240.0))
            .center()
            .gap(sp(1.5))
            .radius(radius::SM)
            .border(1.0, t.border_subtle)
            .fill(t.bg_page)
            .child(icons::file_text(20.0, t.fg_tertiary))
            .child(
                text(format!(
                    "Page {} ({:.0} × {:.0} pt)",
                    page.index + 1,
                    page.width_pt,
                    page.height_pt
                ))
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
            ),
    };

    let mut stage = col()
        .w_full()
        .min_w(0.0)
        .items_center()
        .padding(sp(4.0))
        .fill(t.bg_layer_1)
        .scroll(ScrollSpec::default())
        .child(page_surface);

    if fill {
        stage = stage.grow(1.0).h_full().min_h(0.0);
    } else {
        stage = stage.max_h(560.0);
    }
    stage
}

fn render_page_strip(
    _cx: &Cx<State>,
    t: &Tok,
    key: &str,
    page_key: &str,
    pages: &[types::Page],
    active_idx: usize,
    vertical: bool,
) -> El {
    let mut items: Vec<El> = Vec::with_capacity(pages.len());
    for (idx, p) in pages.iter().enumerate() {
        let active = idx == active_idx;
        let pk = page_key.to_owned();
        let aspect = if p.width_pt > 0.0 && p.height_pt > 0.0 {
            (p.height_pt / p.width_pt) as f32
        } else {
            1.414
        };
        let thumb_w = if vertical { 84.0 } else { 64.0 };
        let thumb_h = (thumb_w * aspect).clamp(44.0, 120.0);

        let thumb_slot = format!("typcard-th:{key}:{idx}");
        let thumb_img = match request_svg_pixels(Some(&thumb_slot), &p.svg, 192) {
            RasterLookup::Ready(px) | RasterLookup::Stale(px) => el()
                .key(format!("typ:th:{key}:{idx}"))
                .w(thumb_w)
                .h(thumb_h)
                .pixels_fit(&px, SurfaceFit::Fit),
            RasterLookup::Pending | RasterLookup::Failed(_) => col()
                .key(format!("typ:thfb:{key}:{idx}"))
                .w(thumb_w)
                .h(thumb_h)
                .center()
                .child(
                    text(format!("{}", idx + 1))
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        };

        let tile = col()
            .key(format!("typ:stitem:{key}:{idx}"))
            .items_center()
            .gap(sp(1.0))
            .padding(sp(1.0))
            .radius(radius::SM)
            .border(
                if active { 2.0 } else { 1.0 },
                if active { t.fg_accent } else { t.border_subtle },
            )
            .fill(if active {
                t.fg_accent.alpha(0.1)
            } else {
                t.bg_page
            })
            .hover_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .label(format!("Page {}", idx + 1))
            .child(thumb_img)
            .child(
                text(format!("{}", idx + 1))
                    .font(text_px(10.0, 13.0, if active { weight::SEMIBOLD } else { weight::NORMAL }))
                    .color(if active { t.fg_accent } else { t.fg_tertiary }),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.set_highlighted_index(&pk, idx);
            });
        items.push(tile);
    }

    if vertical {
        col()
            .key(format!("typ:vstrip:{key}"))
            .w(112.0)
            .h_full()
            .min_h(0.0)
            .gap(sp(2.0))
            .padding(sp(2.0))
            .fill(t.bg_layer_2)
            .border_sides([0.0, 1.0, 0.0, 0.0], t.border_subtle)
            .scroll(ScrollSpec::default())
            .children(items)
    } else {
        row()
            .key(format!("typ:hstrip:{key}"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(sp(2.0))
            .padding(sp(2.0))
            .fill(t.bg_layer_2)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .scroll_x()
            .children(items)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_present_modal(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    present_key: &str,
    page_key: &str,
    output: &types::CompileOutput,
    current_idx: usize,
) -> El {
    let notes_key = format!("typ:presnotes:{key}");
    let strip_key = format!("typ:presstrip:{key}");
    let show_notes = s.ui.is_open(&notes_key);
    let show_strip = s.ui.is_open(&strip_key);
    let total = output.pages.len();
    let idx = current_idx.min(total.saturating_sub(1));
    let slide = &output.pages[idx];

    let slide_notes: Vec<&str> = output
        .notes
        .iter()
        .filter(|n| n.page as usize == idx)
        .map(|n| n.text.as_str())
        .collect();

    let slide_slot = format!("typcard-pres:{key}:{idx}");
    let slide_el = match request_svg_pixels(Some(&slide_slot), &slide.svg, 1920) {
        RasterLookup::Ready(px) | RasterLookup::Stale(px) => el()
            .key(format!("typ:presslide:{key}:{idx}"))
            .w(880.0)
            .h(500.0)
            .radius(radius::SM)
            .clip_rounded(radius::SM)
            .fill(t.bg_page)
            .pixels_fit(&px, SurfaceFit::Fit),
        RasterLookup::Pending | RasterLookup::Failed(_) => col()
            .key(format!("typ:presslidefb:{key}:{idx}"))
            .w(880.0)
            .h(500.0)
            .center()
            .fill(t.bg_layer_1)
            .child(
                text(format!("Slide {} / {}", idx + 1, total))
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_secondary),
            ),
    };

    let pk_prev = page_key.to_owned();
    let pk_next = page_key.to_owned();
    let nk = notes_key.clone();
    let sk = strip_key.clone();
    let prk_close = present_key.to_owned();

    let hud = row()
        .key(format!("typ:preshud:{key}"))
        .w_full()
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(2.0))
        .radius(radius::MD)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .child(
            button_with(
                cx,
                ButtonContent::Icon(icons::chevron_left(14.0, t.fg_primary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("typ:presprev:{key}"))
                    .disabled(idx == 0)
                    .a11y_label("Previous slide"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let c = s.ui.highlighted_index(&pk_prev);
                s.ui.set_highlighted_index(&pk_prev, c.saturating_sub(1));
            }),
        )
        .child(
            text(format!("{} / {}", idx + 1, total))
                .font(text_xs_mono(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(
            button_with(
                cx,
                ButtonContent::Icon(icons::chevron_right(14.0, t.fg_primary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("typ:presnext:{key}"))
                    .disabled(idx + 1 >= total)
                    .a11y_label("Next slide"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let c = s.ui.highlighted_index(&pk_next);
                s.ui.set_highlighted_index(&pk_next, (c + 1).min(total.saturating_sub(1)));
            }),
        )
        .child(spacer())
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::sticky_note(12.0, t.fg_secondary),
                    text: format!("Notes ({})", slide_notes.len()),
                },
                ButtonProps::new(
                    if show_notes {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    },
                    ButtonSize::Xs,
                )
                .key(format!("typ:presnotesbtn:{key}"))
                .has_svg(true),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.toggle(&nk);
            }),
        )
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::columns_2(12.0, t.fg_secondary),
                    text: "Slides".into(),
                },
                ButtonProps::new(
                    if show_strip {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    },
                    ButtonSize::Xs,
                )
                .key(format!("typ:presstripbtn:{key}"))
                .has_svg(true),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.toggle(&sk);
            }),
        )
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::x(12.0, t.fg_primary),
                    text: "Exit".into(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("typ:presexit:{key}"))
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.close(&prk_close);
            }),
        );

    let mut stage_row = row()
        .key(format!("typ:presrow:{key}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(sp(3.0))
        .items_center()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .center()
                .child(slide_el),
        );

    if show_notes {
        let notes_text = if slide_notes.is_empty() {
            "No presenter notes on this slide.".to_owned()
        } else {
            slide_notes.join("\n\n")
        };
        stage_row = stage_row.child(
            col()
                .key(format!("typ:presnotespane:{key}"))
                .w(260.0)
                .h(500.0)
                .padding(sp(3.0))
                .gap(sp(2.0))
                .radius(radius::MD)
                .border(1.0, t.border_subtle)
                .fill(t.bg_layer_2)
                .scroll(ScrollSpec::default())
                .child(
                    text("Presenter notes")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                )
                .child(
                    text(notes_text)
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap(),
                ),
        );
    }

    let pk_key = page_key.to_owned();
    let prk_key = present_key.to_owned();
    let nk_key = notes_key.clone();
    let sk_key = strip_key.clone();

    let mut content = col()
        .key(format!("typ:prescontent:{key}"))
        .w_full()
        .h(620.0)
        .min_w(0.0)
        .gap(sp(2.5))
        .child(stage_row);

    if show_strip {
        content = content.child(render_page_strip(
            cx,
            t,
            &format!("pres:{key}"),
            page_key,
            &output.pages,
            idx,
            false,
        ));
    }
    content = content.child(hud).on_key(move |s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
        match &ev.key {
            Key::Escape => {
                s.ui.close(&prk_key);
                true
            }
            Key::Right | Key::Down | Key::PageDown => {
                let c = s.ui.highlighted_index(&pk_key);
                s.ui.set_highlighted_index(&pk_key, (c + 1).min(total.saturating_sub(1)));
                true
            }
            Key::Left | Key::Up | Key::PageUp => {
                let c = s.ui.highlighted_index(&pk_key);
                s.ui.set_highlighted_index(&pk_key, c.saturating_sub(1));
                true
            }
            Key::Home => {
                s.ui.set_highlighted_index(&pk_key, 0);
                true
            }
            Key::End => {
                s.ui.set_highlighted_index(&pk_key, total.saturating_sub(1));
                true
            }
            Key::Text(ch) if ch == " " => {
                let c = s.ui.highlighted_index(&pk_key);
                s.ui.set_highlighted_index(&pk_key, (c + 1).min(total.saturating_sub(1)));
                true
            }
            Key::Text(ch) if ch.eq_ignore_ascii_case("n") => {
                s.ui.toggle(&nk_key);
                true
            }
            Key::Text(ch) if ch.eq_ignore_ascii_case("t") => {
                s.ui.toggle(&sk_key);
                true
            }
            _ => false,
        }
    });

    let prk_close2 = present_key.to_owned();
    dialog_with(
        cx,
        present_key,
        true,
        content,
        DialogProps::default()
            .max_width(1180.0)
            .padding(sp(3.0))
            .show_close_button(false)
            .a11y_label("Typst presentation mode")
            .on_close(move |s, _tx| {
                s.ui.close(&prk_close2);
            }),
    )
}

fn render_source_pane(
    t: &Tok,
    key: &str,
    source: &str,
    diagnostics: &[types::Diag],
    fill: bool,
) -> El {
    let err_lines: Vec<u32> = diagnostics
        .iter()
        .filter(|d| d.severity == "error" && d.line > 0)
        .map(|d| d.line)
        .collect();

    let mut lines_col = col()
        .key(format!("typ:srclines:{key}"))
        .w_full()
        .min_w(0.0)
        .gap(1.0);

    for (i, line) in source.lines().enumerate() {
        let ln = (i + 1) as u32;
        let is_err = err_lines.contains(&ln);
        lines_col = lines_col.child(
            row()
                .key(format!("typ:ln:{key}:{ln}"))
                .w_full()
                .min_w(0.0)
                .gap(sp(2.5))
                .px(sp(2.0))
                .py(1.0)
                .fill(if is_err {
                    t.status_danger_bg
                } else {
                    rune::Color::TRANSPARENT
                })
                .child(
                    text(format!("{ln:>4}"))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(if is_err {
                            t.status_danger_fg
                        } else {
                            t.fg_tertiary
                        }),
                )
                .child(
                    text(line)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap(),
                ),
        );
    }

    let mut box_el = col()
        .w_full()
        .min_w(0.0)
        .padding(sp(2.0))
        .fill(t.bg_page)
        .scroll(ScrollSpec::default())
        .child(lines_col);

    if fill {
        box_el = box_el.grow(1.0).h_full().min_h(0.0);
    } else {
        box_el = box_el.max_h(380.0);
    }
    box_el
}

fn render_compiling_card(
    t: &Tok,
    key: &str,
    msg: &str,
    line_count: usize,
    fill: bool,
) -> El {
    let mut card = row()
        .key(format!("typ:pending:{key}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(sp(2.5))
        .px(sp(3.5))
        .py(sp(3.0))
        .fill(t.bg_layer_1)
        .child(icons::loader_circle(14.0, t.fg_accent))
        .child(
            text(msg)
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary)
                .truncate(),
        );

    if line_count > 0 {
        card = card.child(spacer()).child(
            text(format!("{line_count} lines"))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    if fill {
        card.h_full().grow(1.0).center()
    } else {
        card.my(sp(2.0))
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_rpc_error_card(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    cache_key: &str,
    rev_key: &str,
    source: &str,
    err_msg: &str,
    fill: bool,
) -> El {
    let diag = types::Diag {
        col: 0,
        end_col: 0,
        end_line: 0,
        file: None,
        hints: vec!["Check that the engine Typst compiler is available and retry.".into()],
        line: 0,
        message: err_msg.to_owned(),
        severity: "error".into(),
    };
    render_diagnostics_card(s, cx, t, key, cache_key, rev_key, source, &[diag], fill)
}

#[allow(clippy::too_many_arguments)]
fn render_diagnostics_card(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    cache_key: &str,
    rev_key: &str,
    source: &str,
    diagnostics: &[types::Diag],
    fill: bool,
) -> El {
    let show_src_key = format!("typ:errsrc:{key}");
    let show_src = s.ui.is_open(&show_src_key);
    let sk = show_src_key.clone();
    let ck_retry = cache_key.to_owned();
    let rk_retry = rev_key.to_owned();

    let header = row()
        .key(format!("typ:errhdr:{key}"))
        .w_full()
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(2.0))
        .fill(t.status_danger_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.status_danger_border)
        .child(icons::alert_triangle(14.0, t.status_danger_fg))
        .child(
            text(format!(
                "Typst compile failed ({} {})",
                diagnostics.len().max(1),
                if diagnostics.len() == 1 { "error" } else { "errors" }
            ))
            .font(text_xs(weight::SEMIBOLD))
            .color(t.status_danger_fg)
            .truncate(),
        )
        .child(spacer())
        .child(
            button_with(
                cx,
                ButtonContent::Text(if show_src {
                    "Hide source".into()
                } else {
                    "Source".into()
                }),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("typ:errsrcbtn:{key}")),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.toggle(&sk);
            }),
        )
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::refresh_cw(12.0, t.fg_primary),
                    text: "Retry".into(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("typ:errretry:{key}"))
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                invalidate_compile(&ck_retry);
                let rev = s.ui.highlighted_index(&rk_retry);
                s.ui.set_highlighted_index(&rk_retry, rev.wrapping_add(1));
            }),
        );

    let mut diag_rows = col()
        .key(format!("typ:diags:{key}"))
        .w_full()
        .min_w(0.0)
        .padding(sp(3.0))
        .gap(sp(2.0));

    for (i, d) in diagnostics.iter().enumerate() {
        let loc = if d.line > 0 {
            match &d.file {
                Some(f) => format!("{f}:{}:{}", d.line, d.col.max(1)),
                None => format!("line {}:{}", d.line, d.col.max(1)),
            }
        } else {
            d.file.clone().unwrap_or_else(|| "typst".into())
        };
        let mut item = col()
            .key(format!("typ:diag:{key}:{i}"))
            .w_full()
            .min_w(0.0)
            .gap(sp(1.0))
            .child(
                row()
                    .items_center()
                    .gap(sp(2.0))
                    .child(badge(cx, loc, BadgeVariant::Destructive))
                    .child(
                        text(&d.message)
                            .font(text_xs_mono(weight::MEDIUM))
                            .color(t.fg_primary)
                            .wrap(),
                    ),
            );
        for (hi, hint) in d.hints.iter().enumerate() {
            item = item.child(
                text(format!("hint: {hint}"))
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap()
                    .key(format!("typ:hint:{key}:{i}:{hi}")),
            );
        }
        diag_rows = diag_rows.child(item);
    }

    let mut card = col()
        .key(format!("typ:errcard:{key}"))
        .w_full()
        .min_w(0.0)
        .items_start()
        .radius(radius::MD)
        .clip_rounded(radius::MD)
        .border(1.0, t.status_danger_border)
        .fill(t.bg_layer_1)
        .child(header)
        .child(diag_rows);

    if show_src && !source.is_empty() {
        card = card.child(
            render_source_pane(t, key, source, diagnostics, false)
                .key(format!("typ:srcbox:{key}")),
        );
    }

    if fill {
        card.h_full().grow(1.0)
    } else {
        card.my(sp(2.0))
    }
}
