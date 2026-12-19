//! Port of `crates/desktop/ui/src/components/chat/Mermaid.tsx` and
//! `crates/desktop/ui/src/components/artifacts/MermaidView.tsx`.
//!
//! Renders Mermaid diagrams natively via `rune_kit::mermaid` inside [`super::diagram_frame`],
//! with Diagram/Source toggle, Copy SVG, Export SVG/PNG, fullscreen modal / `Diagram` tile,
//! and an inline error fallback card with source disclosure.
//!
//! Owned by lane `session-artifacts`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use rune::{Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_kit::MarkdownStyle;

use crate::app::State;
use crate::icons;
use crate::session::diagram_frame::{DiagramFrameConfig, hash_stem, view_frame_ext};
use crate::theme::{Tok, radius, sp, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit;
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with, tooltip,
};

thread_local! {
    static MERMAID_META_CACHE: RefCell<HashMap<(u64, usize, bool), Result<Option<String>, String>>> =
        RefCell::new(HashMap::new());
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn cached_mermaid_meta(
    cx: &Cx<State>,
    trimmed: &str,
    src_hash: u64,
    dark: bool,
    max_width: f32,
) -> Result<Option<String>, String> {
    let cache_key = (src_hash, trimmed.len(), dark);
    if let Some(hit) = MERMAID_META_CACHE.with(|c| c.borrow().get(&cache_key).cloned()) {
        return hit;
    }
    let kit = theme_kit::kit(cx);
    let md_style = MarkdownStyle::from_kit(&kit);
    let entry = match rune_kit::mermaid::try_svg_bare(trimmed, &md_style) {
        Ok(svg) => Ok(Some(svg)),
        Err(_) => match rune_kit::mermaid::try_drawing(trimmed, &md_style, max_width) {
            Ok(_) => Ok(None),
            Err(err) => Err(err.to_string()),
        },
    };
    MERMAID_META_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() > 64 {
            map.clear();
        }
        map.insert(cache_key, entry.clone());
    });
    entry
}

/// Frozen seam (`CONTRACT.md`): inline Mermaid fence card in the chat transcript.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    session_id: &str,
) -> El {
    render_mermaid(s, cx, key, source, session_id, None, false)
}

/// Full-bleed Mermaid viewer for `.mmd` / `.mermaid` artifacts (`MermaidView.tsx`).
pub fn view_fill(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    session_id: &str,
    name: Option<&str>,
) -> El {
    render_mermaid(s, cx, key, source, session_id, name, true)
}

fn render_mermaid(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    session_id: &str,
    name: Option<&str>,
    fill: bool,
) -> El {
    let t = tok(cx);
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return col()
            .key(format!("mmd:empty:{key}"))
            .w_full()
            .min_w(0.0)
            .min_h(if fill { 220.0 } else { 120.0 })
            .center()
            .gap(sp(2.0))
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.bg_layer_1)
            .child(icons::workflow(16.0, t.fg_tertiary))
            .child(
                text("Rendering diagram…")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    }

    let source_key = format!("mmd:src:{key}");
    let copied_src_key = format!("mmd:src_copied:{key}");
    let show_source = s.ui.is_open(&source_key);
    let copied_src = s.ui.is_open(&copied_src_key);

    // Toggle segmented pill: Diagram | Source
    let mode_toggle = build_mode_toggle(cx, t, &source_key, show_source);

    if show_source {
        return render_source_card(
            cx,
            t,
            key,
            trimmed,
            &copied_src_key,
            copied_src,
            mode_toggle,
            fill,
        );
    }

    let dark = cx.system_dark();
    let src_hash = hash_str(trimmed);
    let max_width = if fill { 1200.0 } else { 780.0 };
    let stem = name
        .map(|n| n.trim_end_matches(".mmd").trim_end_matches(".mermaid").to_owned())
        .unwrap_or_else(|| hash_stem("mermaid", trimmed));

    match cached_mermaid_meta(cx, trimmed, src_hash, dark, max_width) {
        Ok(svg) => {
            let body = rune::memo(
                format!("mmd:draw:{key}"),
                (src_hash, trimmed.len(), dark, fill),
                || {
                    let kit = theme_kit::kit(cx);
                    let md_style = MarkdownStyle::from_kit(&kit);
                    match rune_kit::mermaid::try_drawing(trimmed, &md_style, max_width) {
                        Ok(d) => el().child(d.el),
                        Err(_) => el(),
                    }
                },
            );
            let fs_open = s.ui.is_open(&format!("df:fs:{key}"));
            let fs_drawing = if fs_open {
                Some(rune::memo(
                    format!("mmd:fsdraw:{key}"),
                    (src_hash, trimmed.len(), dark),
                    || {
                        let kit = theme_kit::kit(cx);
                        let md_style = MarkdownStyle::from_kit(&kit);
                        match rune_kit::mermaid::try_drawing(trimmed, &md_style, 1400.0) {
                            Ok(d) => el().child(d.el),
                            Err(_) => el(),
                        }
                    },
                ))
            } else {
                None
            };
            let mut cfg = DiagramFrameConfig::new(key, "Mermaid", session_id);
            cfg.name = &stem;
            cfg.svg = svg.as_deref();
            cfg.fill = fill;
            cfg.min_height = 160.0;
            cfg.extra_actions = vec![mode_toggle];
            cfg.fullscreen_body = fs_drawing;
            view_frame_ext(s, cx, cfg, body)
        }
        Err(err) => render_error_card(
            s,
            cx,
            t,
            key,
            trimmed,
            &err,
            &copied_src_key,
            copied_src,
            fill,
        ),
    }
}

fn build_mode_toggle(cx: &Cx<State>, t: &Tok, source_key: &str, show_source: bool) -> El {
    let k_diag = source_key.to_owned();
    let k_src = source_key.to_owned();

    let diag_btn = button_with(
        cx,
        ButtonContent::Text("Diagram".into()),
        ButtonProps::new(
            if !show_source {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            },
            ButtonSize::Xs,
        )
        .key(format!("{source_key}:diag"))
        .a11y_label("Show diagram"),
    )
    .press_on_return()
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        s.ui.close(&k_diag);
    });

    let src_btn = button_with(
        cx,
        ButtonContent::Text("Source".into()),
        ButtonProps::new(
            if show_source {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            },
            ButtonSize::Xs,
        )
        .key(format!("{source_key}:src"))
        .a11y_label("Show Mermaid source"),
    )
    .press_on_return()
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        s.ui.open(&k_src);
    });

    row()
        .key(format!("{source_key}:seg"))
        .items_center()
        .gap(2.0)
        .padding(2.0)
        .radius(radius::SM)
        .fill(t.bg_layer_2)
        .child(diag_btn)
        .child(src_btn)
}

#[allow(clippy::too_many_arguments)]
fn render_source_card(
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    source: &str,
    copied_key: &str,
    copied: bool,
    mode_toggle: El,
    fill: bool,
) -> El {
    let src_copy = source.to_owned();
    let ck = copied_key.to_owned();
    let copy_btn = tooltip(
        button_with(
            cx,
            ButtonContent::Icon(if copied {
                icons::check(12.0, t.status_success_fg)
            } else {
                icons::copy(12.0, t.fg_secondary)
            }),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("mmd:copy:{key}"))
                .a11y_label("Copy Mermaid source"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.copy(src_copy.clone());
            s.ui.open(&ck);
        }),
        if copied { "Copied" } else { "Copy source" },
    );

    let header = row()
        .key(format!("mmd:srchdr:{key}"))
        .w_full()
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(1.5))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_2)
        .child(icons::workflow(13.0, t.fg_tertiary))
        .child(
            text("Mermaid source")
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_secondary)
                .truncate(),
        )
        .child(spacer())
        .child(mode_toggle)
        .child(copy_btn);

    let code_body = col()
        .key(format!("mmd:srcbody:{key}"))
        .w_full()
        .min_w(0.0)
        .padding(sp(3.0))
        .scroll(ScrollSpec::default())
        .max_h(if fill { 900.0 } else { 360.0 })
        .child(
            text(source)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_primary)
                .wrap(),
        );

    let mut card = col()
        .key(format!("mmd:srccard:{key}"))
        .w_full()
        .min_w(0.0)
        .clip_soft(0.0)
        .child(header)
        .child(code_body);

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
    card
}

#[allow(clippy::too_many_arguments)]
fn render_error_card(
    s: &State,
    cx: &Cx<State>,
    t: &Tok,
    key: &str,
    source: &str,
    err_msg: &str,
    copied_key: &str,
    copied: bool,
    fill: bool,
) -> El {
    let reveal_key = format!("mmd:errsrc:{key}");
    let show_src = s.ui.is_open(&reveal_key);
    let rk = reveal_key.clone();
    let src_copy = source.to_owned();
    let ck = copied_key.to_owned();

    let header = row()
        .key(format!("mmd:errhdr:{key}"))
        .w_full()
        .items_center()
        .gap(sp(2.0))
        .px(sp(3.0))
        .py(sp(2.0))
        .fill(t.status_danger_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.status_danger_border)
        .child(icons::alert_triangle(14.0, t.status_danger_fg))
        .child(
            text("Diagram unavailable")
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
                    "Show source".into()
                }),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("mmd:errtoggle:{key}")),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.toggle(&rk);
            }),
        )
        .child(
            tooltip(
                button_with(
                    cx,
                    ButtonContent::Icon(if copied {
                        icons::check(12.0, t.status_success_fg)
                    } else {
                        icons::copy(12.0, t.fg_secondary)
                    }),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("mmd:errcopy:{key}"))
                        .a11y_label("Copy Mermaid source"),
                )
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.copy(src_copy.clone());
                    s.ui.open(&ck);
                }),
                if copied { "Copied" } else { "Copy source" },
            ),
        );

    let mut body = col()
        .key(format!("mmd:errbody:{key}"))
        .w_full()
        .min_w(0.0)
        .padding(sp(3.0))
        .gap(sp(2.0))
        .child(
            text(err_msg)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );

    if show_src {
        body = body.child(
            col()
                .key(format!("mmd:errsrcbox:{key}"))
                .w_full()
                .min_w(0.0)
                .padding(sp(2.5))
                .radius(radius::SM)
                .border(1.0, t.border_subtle)
                .fill(t.bg_page)
                .scroll(ScrollSpec::default())
                .max_h(260.0)
                .child(
                    text(source)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap(),
                ),
        );
    }

    let mut card = col()
        .key(format!("mmd:errcard:{key}"))
        .w_full()
        .min_w(0.0)
        .items_start()
        .radius(radius::MD)
        .clip_rounded(radius::MD)
        .border(1.0, t.status_danger_border)
        .fill(t.bg_layer_1)
        .child(header)
        .child(body);

    if fill {
        card = card.h_full().grow(1.0);
    } else {
        card = card.my(sp(2.0));
    }
    card
}
