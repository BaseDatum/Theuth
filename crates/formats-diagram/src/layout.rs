//! layout-rs (MIT) layout and SVG for DOT and PlantUML's graph diagrams. layout-rs has no clusters, so cluster
//! boxes are drawn here: the padded bounding box of each cluster's laid-out members, nested clusters inset.

use crate::guarded;
use crate::model::{Cluster, Graph};
use formats::FmtError;
use layout::adt::dag::NodeHandle;
use layout::backends::svg::SVGWriter;
use layout::gv::{DotParser, GraphBuilder};
use std::collections::HashMap;

type Rect = (f64, f64, f64, f64); // x0, y0, x1, y1

/// Lay out DOT source with layout-rs; returns the SVG and, per declared node (in order of first appearance),
/// its laid-out bounding box.
fn run(src: &str) -> Result<(String, Vec<Rect>), FmtError> {
    let src = src.to_string();
    guarded("dot layout", move || {
        let mut parser = DotParser::new(&src);
        let ast = parser.process().map_err(FmtError::Parse)?;
        let mut gb = GraphBuilder::new();
        gb.visit_graph(&ast);
        let mut vg = gb.get();
        let n = vg.num_nodes();
        if n == 0 {
            return Err(FmtError::Parse("graph has no nodes".into()));
        }
        let mut svg = SVGWriter::new();
        vg.do_it(false, false, false, &mut svg);
        let boxes = (0..n)
            .map(|i| {
                let (a, b) = vg.pos(NodeHandle::new(i)).bbox(false);
                (a.x, a.y, b.x, b.y)
            })
            .collect();
        let svg = svg.finalize().replace(
            "font-family: Times, serif;",
            "font-family: Helvetica, Arial, sans-serif;",
        );
        Ok((svg, boxes))
    })?
}

/// Lay out DOT source as written.
#[cfg(feature = "dot")]
pub(crate) fn layout_dot(src: &str) -> Result<String, FmtError> {
    run(src).map(|(svg, _)| svg)
}

/// Lay out the normalized graph and draw its clusters.
pub(crate) fn layout_graph(g: &Graph) -> Result<String, FmtError> {
    let (dot, order) = g.to_dot_ordered();
    let (svg, boxes) = run(&dot)?;
    if g.clusters.is_empty() {
        return Ok(svg);
    }
    let at: HashMap<&str, Rect> = order.iter().map(String::as_str).zip(boxes).collect();
    Ok(draw_clusters(&svg, g, &at))
}

const PAD: f64 = 12.0;
const LABEL_H: f64 = 20.0;

fn union(a: Option<Rect>, b: Rect) -> Rect {
    match a {
        None => b,
        Some(a) => (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)),
    }
}

/// Box of a cluster: its member nodes and child cluster boxes, padded, with room for the label on top.
fn cluster_box(
    g: &Graph,
    c: &Cluster,
    at: &HashMap<&str, Rect>,
    out: &mut Vec<(usize, Rect, Cluster)>,
    depth: usize,
) -> Option<Rect> {
    let mut r: Option<Rect> = None;
    for n in g
        .nodes
        .iter()
        .filter(|n| n.cluster.as_deref() == Some(c.id.as_str()))
    {
        if let Some(b) = at.get(n.id.as_str()) {
            r = Some(union(r, *b));
        }
    }
    for child in g
        .clusters
        .iter()
        .filter(|k| k.parent.as_deref() == Some(c.id.as_str()))
    {
        if let Some(b) = cluster_box(g, child, at, out, depth + 1) {
            r = Some(union(r, b));
        }
    }
    let (x0, y0, x1, y1) = r?;
    let b = (x0 - PAD, y0 - PAD - LABEL_H, x1 + PAD, y1 + PAD);
    out.push((depth, b, c.clone()));
    Some(b)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Colour attribute values usable in SVG (`#rrggbb`, names); Graphviz lists like `red:blue` keep the first.
fn colour(v: Option<&String>) -> Option<String> {
    let v = v?.split(':').next()?.trim();
    (!v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '#'))
        .then(|| v.to_string())
}

fn draw_clusters(svg: &str, g: &Graph, at: &HashMap<&str, Rect>) -> String {
    let mut boxes = Vec::new();
    for c in g.clusters.iter().filter(|c| {
        c.parent
            .as_deref()
            .is_none_or(|p| !g.clusters.iter().any(|k| k.id == p))
    }) {
        cluster_box(g, c, at, &mut boxes, 0);
    }
    if boxes.is_empty() {
        return svg.to_string();
    }
    // Outer clusters first so inner ones paint on top.
    boxes.sort_by_key(|(d, _, _)| *d);
    let mut layer = String::from("<g class=\"clusters\">\n");
    for (_, (x0, y0, x1, y1), c) in &boxes {
        let style = c.attrs.get("style").map(String::as_str).unwrap_or("");
        let stroke = colour(c.attrs.get("pencolor"))
            .or_else(|| colour(c.attrs.get("color")))
            .unwrap_or_else(|| "#8a94a6".into());
        let fill = colour(c.attrs.get("fillcolor"))
            .or_else(|| colour(c.attrs.get("bgcolor")))
            .or_else(|| {
                style
                    .contains("filled")
                    .then(|| colour(c.attrs.get("color")))
                    .flatten()
            })
            .unwrap_or_else(|| "#f3f5f9".into());
        let dash = if style.contains("dashed") {
            " stroke-dasharray=\"6 4\""
        } else if style.contains("dotted") {
            " stroke-dasharray=\"2 3\""
        } else {
            ""
        };
        let rx = if style.contains("rounded") { 10 } else { 3 };
        let font = colour(c.attrs.get("fontcolor")).unwrap_or_else(|| "#2b2f36".into());
        layer.push_str(&format!(
            "<rect x=\"{x0:.1}\" y=\"{y0:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"{rx}\" fill=\"{fill}\" fill-opacity=\"0.6\" stroke=\"{stroke}\" stroke-width=\"1.2\"{dash}/>\n",
            x1 - x0,
            y1 - y0
        ));
        layer.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" font-family=\"Helvetica, Arial, sans-serif\" font-size=\"13\" font-weight=\"bold\" fill=\"{font}\">{}</text>\n",
            x0 + 8.0,
            y0 + 15.0,
            esc(&c.label)
        ));
    }
    layer.push_str("</g>\n");
    let (mut lo_x, mut lo_y, mut hi_x, mut hi_y) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for (_, (x0, y0, x1, y1), _) in &boxes {
        lo_x = lo_x.min(*x0 - 5.0);
        lo_y = lo_y.min(*y0 - 5.0);
        hi_x = hi_x.max(*x1 + 5.0);
        hi_y = hi_y.max(*y1 + 5.0);
    }
    // Under the nodes: right after layout-rs's <style> block, else after the root tag.
    let at_pos = svg
        .find("</style>")
        .map(|i| i + "</style>".len())
        .or_else(|| {
            svg.find("<svg")
                .and_then(|i| svg[i..].find('>').map(|j| i + j + 1))
        });
    let Some(pos) = at_pos else {
        return svg.to_string();
    };
    let mut out = format!("{}\n{}{}", &svg[..pos], layer, &svg[pos..]);
    grow_view(&mut out, lo_x, lo_y, hi_x, hi_y);
    out
}

/// Widens the root viewBox (and width/height) to include `lo..hi`.
fn grow_view(svg: &mut String, lo_x: f64, lo_y: f64, hi_x: f64, hi_y: f64) {
    let Some(s) = svg.find("<svg") else { return };
    let Some(e) = svg[s..].find('>').map(|j| s + j) else {
        return;
    };
    let tag = &svg[s..e];
    let attr = |name: &str| -> Option<f64> {
        let k = format!("{name}=\"");
        let i = tag.find(&k)? + k.len();
        tag[i..].split('"').next()?.parse().ok()
    };
    let (Some(w), Some(h)) = (attr("width"), attr("height")) else {
        return;
    };
    let x0 = lo_x.min(0.0);
    let y0 = lo_y.min(0.0);
    let w2 = hi_x.max(w) - x0;
    let h2 = hi_y.max(h) - y0;
    let new_tag = format!(
        "<svg width=\"{w2:.1}\" height=\"{h2:.1}\" viewBox=\"{x0:.1} {y0:.1} {w2:.1} {h2:.1}\" xmlns=\"http://www.w3.org/2000/svg\""
    );
    svg.replace_range(s..e, &new_tag);
}
