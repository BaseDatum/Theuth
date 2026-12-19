//! `json-render` + `openui` + `widgets` generative surface system (`SurfaceSpec`, `SurfaceElement`, `JsonRenderFence`).
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/chat/surface/*`.

#![allow(dead_code, unused_variables)]

use std::collections::BTreeMap;

use rune::{Cursor, Cx, El, TextStyle, col, el, row, text};
use serde::{Deserialize, Serialize};

use crate::app::State;
use crate::theme::{font, tok};

pub mod catalog;
pub mod diagrams;
pub mod openui;
pub mod parse;
pub mod registry;
pub mod widgets;

pub use registry::DeckInteractCtx;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceElement {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub props: serde_json::Value,
    #[serde(default)]
    pub children: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SurfaceSpec {
    pub root: String,
    pub elements: BTreeMap<String, SurfaceElement>,
}

/// Ambient rendering context for a surface fence (ports `FenceContext.tsx`).
#[derive(Clone, Debug, Default)]
pub struct FenceCtx {
    pub streaming: bool,
    pub session_id: String,
    pub bare: bool,
    pub deck: Option<DeckInteractCtx>,
}

/// Quiet disclosure fallback rendered when a closed surface/diagram fence cannot be parsed
/// (ports `FenceFallback` in `FenceContext.tsx`: `◌ diagram omitted · show source`).
pub fn view_fence_fallback(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    label: &str,
    detail: Option<&str>,
) -> El {
    let t = tok(cx);
    let src_key = format!("{key}/show-source");
    let open = s.ui.is_open(&src_key);
    let toggle_key = src_key.clone();

    let toggle_label = if open { "hide source" } else { "show source" };
    let header = row()
        .w_fit()
        .items_center()
        .gap(6.0)
        .px(8.0)
        .py(4.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover_fill(t.bg_layer_2.alpha(0.55))
        .press_on_return()
        .a11y_label(format!("{label} — {toggle_label}"))
        .on_press(move |s: &mut State| {
            s.ui.toggle(toggle_key.clone());
        })
        .child(
            text("◌")
                .font(TextStyle::new(11.5, 400.0).lh(15.0).family(font::SANS))
                .color(t.fg_tertiary),
        )
        .child(
            text(label)
                .font(TextStyle::new(11.5, 400.0).lh(15.0).family(font::SANS))
                .color(t.fg_secondary),
        )
        .child(
            text("·")
                .font(TextStyle::new(11.5, 400.0).lh(15.0).family(font::SANS))
                .color(t.fg_tertiary),
        )
        .child(
            text(toggle_label)
                .font(TextStyle::new(11.5, 500.0).lh(15.0).family(font::SANS))
                .color(t.fg_accent),
        );

    let mut out = col().key(key).w_full().min_w(0.0).gap(6.0).child(header);
    if open {
        let mut panel = col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .padding(10.0)
            .radius(8.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle);
        if let Some(reason) = detail.filter(|d| !d.is_empty()) {
            panel = panel.child(
                text(reason)
                    .font(TextStyle::new(11.0, 500.0).lh(15.0).family(font::SANS))
                    .color(t.status_warning_fg)
                    .wrap(),
            );
        }
        panel = panel.child(
            row()
                .w_full()
                .min_w(0.0)
                .scroll_x()
                .child(
                    text(source)
                        .font(TextStyle::new(11.5, 400.0).lh(17.0).mono())
                        .color(t.fg_secondary),
                ),
        );
        out = out.child(panel);
    }
    out
}

/// Frozen public seam: parse an incremental `json-render` spec and render it through the registry.
pub fn view_json_render_fence(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    streaming: bool,
    session_id: &str,
) -> El {
    let ctx = FenceCtx {
        streaming,
        session_id: session_id.to_owned(),
        bare: false,
        deck: None,
    };
    view_json_render_fence_with_ctx(s, cx, key, source, &ctx)
}

/// Extended entry point supporting bare-mode unwrapping and interactive [`DeckInteractCtx`].
pub fn view_json_render_fence_with_ctx(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    source: &str,
    ctx: &FenceCtx,
) -> El {
    let t = tok(cx);

    match parse::parse_spec_detailed(source, ctx.streaming) {
        Ok(outcome) => {
            let spec = if ctx.bare {
                parse::unwrap_bare_spec(outcome.spec)
            } else {
                outcome.spec
            };
            let rendered = registry::render_node_with_deck(
                s,
                cx,
                &spec,
                &spec.root,
                key,
                &ctx.session_id,
                ctx.deck.as_ref(),
            );
            let mut wrap = col().key(key).w_full().min_w(0.0).gap(4.0).child(rendered);
            if ctx.streaming {
                wrap = wrap.child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .pt(2.0)
                        .child(el().size(6.0, 6.0).radius(9999.0).fill(t.fg_accent))
                        .child(
                            text("Streaming surface…")
                                .font(TextStyle::new(10.5, 400.0).lh(14.0).family(font::SANS))
                                .color(t.fg_tertiary),
                        ),
                );
            }
            wrap
        }
        Err(err) => {
            if ctx.streaming {
                // While streaming, wait quietly without flashing an error banner.
                row()
                    .key(key)
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(8.0)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(el().size(6.0, 6.0).radius(9999.0).fill(t.fg_accent))
                    .child(
                        text("Rendering surface…")
                            .font(TextStyle::new(11.5, 400.0).lh(16.0).family(font::SANS))
                            .color(t.fg_tertiary),
                    )
            } else {
                view_fence_fallback(s, cx, key, source, "diagram omitted", Some(&err))
            }
        }
    }
}
