//! Port of `crates/desktop/ui/src/components/tiles/kinds/diagram.tsx`:
//! renders a full-pane diagram inside [`TileFrame`] wrapped with
//! [`crate::session::diagram_frame::view_frame`], with header copy & reset controls.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use rune::{Cx, El, Pixels, ScrollSpec, SurfaceFit, SvgRasterOptions, Tx, col, el, text};

use crate::app::State;
use crate::icons;
use crate::panes::tiles::host;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, header_icon_button};
use crate::panes::TileRecord;
use crate::theme::{radius, text_sm, text_xs_mono, tok, weight};

fn svg_tile_cache() -> &'static Mutex<HashMap<String, Option<Pixels>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Pixels>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn rasterize_svg_cached(cache_key: &str, svg: &str) -> Option<Pixels> {
    if let Ok(g) = svg_tile_cache().lock()
        && let Some(cached) = g.get(cache_key)
    {
        return cached.clone();
    }
    let decoded = rune::svg_rgba_with_options(svg.as_bytes(), &SvgRasterOptions::new(1600))
        .ok()
        .map(|(w, h, rgba)| Pixels::from_rgba(w, h, rgba));
    if let Ok(mut g) = svg_tile_cache().lock() {
        if g.len() > 64 {
            g.clear();
        }
        g.insert(cache_key.to_owned(), decoded.clone());
    }
    decoded
}

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let t = tok(cx);
    let tile_id = tile.id.clone();

    let label = tile
        .props
        .get("label")
        .or_else(|| tile.props.get("title"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if tile.title.trim().is_empty() {
                "Diagram"
            } else {
                tile.title.as_str()
            }
        });

    let svg_markup = tile
        .props
        .get("svg")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty());

    let source_text = tile
        .props
        .get("source")
        .or_else(|| tile.props.get("code"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty());

    let diagram_kind = tile
        .props
        .get("diagramKind")
        .or_else(|| tile.props.get("kind"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty());

    let diagram_props = tile
        .props
        .get("spec")
        .or_else(|| tile.props.get("diagramProps"))
        .or_else(|| tile.props.get("props"));

    let host_session = host::host_session_of(s, tile).unwrap_or(tile.host_session.as_str());
    let src_toggle_key = format!("tile/{tile_id}/diagram-show-source");
    let show_source = s.ui.is_open(&src_toggle_key);

    let mut actions = Vec::new();
    if svg_markup.is_some() || source_text.is_some() {
        let toggle_key_cb = src_toggle_key.clone();
        actions.push(header_icon_button(
            cx,
            format!("tile/{tile_id}/diagram-source-toggle"),
            if show_source {
                "Show rendered diagram"
            } else {
                "Show diagram source"
            },
            if show_source {
                icons::eye(15.0, t.fg_accent)
            } else {
                icons::code(15.0, t.fg_secondary).group_color(t.foreground)
            },
            show_source,
            move |s: &mut State, _tx: &mut Tx| {
                s.ui.toggle(&toggle_key_cb);
            },
        ));
    }

    if let Some(copy_payload) = svg_markup.or(source_text).map(str::to_owned) {
        actions.push(header_icon_button(
            cx,
            format!("tile/{tile_id}/diagram-copy"),
            "Copy source",
            icons::copy(15.0, t.fg_secondary).group_color(t.foreground),
            false,
            move |_s: &mut State, tx: &mut Tx| {
                tx.copy(copy_payload.clone());
            },
        ));
    }

    let frame_key = format!("tile/{tile_id}/diagram");

    let body = if show_source
        && let Some(src) = source_text.or(svg_markup)
    {
        col()
            .key(format!("tile/{tile_id}/diagram-src"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(16.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .w_full()
                    .padding(12.0)
                    .radius(radius::MD)
                    .fill(t.card)
                    .border(1.0, t.border)
                    .child(
                        text(src)
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_secondary)
                            .w_full()
                            .wrap(),
                    ),
            )
    } else if let (Some(kind), Some(dprops)) = (diagram_kind, diagram_props) {
        col()
            .key(format!("tile/{tile_id}/diagram-spec"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(12.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(crate::session::surface::diagrams::render_diagram(
                s,
                cx,
                kind,
                dprops,
                &frame_key,
                host_session,
            ))
    } else if let Some(svg) = svg_markup {
        let cache_key = format!("{tile_id}:{}", svg.len());
        let inner = if let Some(px) = rasterize_svg_cached(&cache_key, svg) {
            el().key(format!("tile/{tile_id}/diagram-svg-img"))
                .w_full()
                .grow(1.0)
                .min_h(260.0)
                .pixels_fit(&px, SurfaceFit::Fit)
        } else {
            col()
                .key(format!("tile/{tile_id}/diagram-svg-fallback"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(16.0)
                .child(
                    text(svg)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                )
        };
        crate::session::diagram_frame::view_frame(s, cx, &frame_key, label, host_session, inner)
    } else if let Some(src) = source_text {
        // Check if `source` is a JSON diagram spec (`{"type": "BarChart", "props": ...}`)
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(src)
            && let Some(kind) = val
                .get("type")
                .or_else(|| val.get("kind"))
                .and_then(|v| v.as_str())
        {
            let props = val.get("props").unwrap_or(&val);
            col()
                .key(format!("tile/{tile_id}/diagram-json"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(12.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(crate::session::surface::diagrams::render_diagram(
                    s,
                    cx,
                    kind,
                    props,
                    &frame_key,
                    host_session,
                ))
        } else {
            // Render Mermaid source natively via `mermaid_card::view_fill`
            col()
                .key(format!("tile/{tile_id}/diagram-mermaid"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(12.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(crate::session::mermaid_card::view_fill(
                    s,
                    cx,
                    &frame_key,
                    src,
                    host_session,
                    Some(label),
                ))
        }
    } else {
        col()
            .key(format!("tile/{tile_id}/diagram-empty"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .padding(24.0)
            .child(
                text("No diagram content available.")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    };

    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, actions, body)
}
