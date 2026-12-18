//! Legacy binary Visio (.vsd / .vss / .vst, Visio 2000-2003 format versions 6 and 11) through
//! unfair-codec-visio (MPL-2.0), mapped into the same page/shape model as .vsdx. Read-only:
//! inspect, query, render, convert (svg, png, json, csv, drawio, vsdx) and diff reuse the Visio
//! code paths. The reader does not expose Connects records, so connector glue is inferred from
//! where each connector's end points land.

use crate::drawio::dom::escape;
use crate::vsdx::{VConnection, VPage, VShape, Vsdx};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

pub const CFB_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const PX: f64 = 96.0;

pub struct Vsd;

static INFO: FormatInfo = FormatInfo {
    id: "vsd",
    name: "Microsoft Visio drawing, legacy binary (VSD, Visio 2000-2003)",
    family: "diagram",
    extensions: &["vsd", "vss", "vst"],
    used_for: "Visio 2000-2003 binary drawings: pages, shapes, text, connectors; render, convert to vsdx/drawio/svg/png, diff",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["svg", "png", "json", "csv", "drawio", "vsdx"],
};

/// The reader's drawing JSON: {"version", "pages": [{"name","background","width_in","height_in","shapes":[...]}]}.
pub fn parse(path: &Path) -> Result<Value, FmtError> {
    let data = std::fs::read(path)?;
    unfair_codec_visio::read_vsd(&data).map_err(|e| FmtError::Parse(format!("vsd: {e}")))
}

fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// Shape frame in page inches: (left, top, w, h), y down.
fn frame(shape: &Value, origin: (f64, f64), parent_h: f64) -> Option<(f64, f64, f64, f64)> {
    let x = shape.get("xform")?;
    let (w, h) = (f(x, "width").unwrap_or(0.0), f(x, "height").unwrap_or(0.0));
    let (px, py) = (f(x, "pin_x")?, f(x, "pin_y")?);
    let (lx, ly) = (
        f(x, "pin_loc_x").unwrap_or(w / 2.0),
        f(x, "pin_loc_y").unwrap_or(h / 2.0),
    );
    Some((
        origin.0 + px - lx,
        origin.1 + (parent_h - (py - ly) - h),
        w,
        h,
    ))
}

fn walk(
    out: &mut Vec<VShape>,
    page: (usize, &str),
    shape: &Value,
    parent: Option<u32>,
    origin: (f64, f64),
    parent_h: f64,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    let Some(id) = shape.get("id").and_then(Value::as_u64) else {
        return;
    };
    let id = id as u32;
    let fr = frame(shape, origin, parent_h);
    let line = shape.get("xform1d").and_then(|x| {
        Some([
            origin.0 + f(x, "begin_x")?,
            origin.1 + parent_h - f(x, "begin_y")?,
            origin.0 + f(x, "end_x")?,
            origin.1 + parent_h - f(x, "end_y")?,
        ])
    });
    let ty = shape.get("type").and_then(Value::as_str).unwrap_or("shape");
    let kind = if line.is_some() { "connector" } else { ty };
    let colour = |o: &str, k: &str| {
        shape
            .get(o)
            .and_then(|v| v.get(k))
            .and_then(Value::as_str)
            .filter(|c| c.len() == 7)
            .map(String::from)
    };
    let filled = shape
        .get("fill")
        .and_then(|v| v.get("pattern"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        != 0;
    let ellipse = shape
        .get("geometry")
        .and_then(Value::as_array)
        .is_some_and(|g| {
            g.iter()
                .flat_map(|s| {
                    s.get("elements")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                })
                .any(|e| e.get("cmd").and_then(Value::as_str) == Some("ellipse"))
        });
    out.push(VShape {
        page: page.0,
        page_name: page.1.to_string(),
        id,
        name: format!("{}{}", if ellipse { "Ellipse." } else { "" }, id),
        parent,
        master: None,
        kind: kind.into(),
        text: shape
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        data: BTreeMap::new(),
        bounds: fr.map(|(x, y, w, h)| [x, y, w, h]),
        line,
        fill: colour("fill", "foreground").filter(|_| filled),
        line_color: colour("line", "colour"),
    });
    if let Some((x, y, _, h)) = fr {
        for c in shape
            .get("children")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            walk(out, page, c, Some(id), (x, y), h, depth + 1);
        }
    }
}

fn page_list(doc: &Value) -> Vec<&Value> {
    let pages: Vec<&Value> = doc
        .get("pages")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let bg = |p: &&Value| {
        p.get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    pages
        .iter()
        .filter(|p| !bg(p))
        .chain(pages.iter().filter(|p| bg(p)))
        .copied()
        .collect()
}

/// Glue is not stored in a form the reader exposes: attach each connector end to the smallest
/// non-connector shape whose box (grown by 0.05 in) contains that end point.
fn infer_connections(ordinal: usize, shapes: &[VShape]) -> Vec<VConnection> {
    let hit = |x: f64, y: f64, me: u32| {
        shapes
            .iter()
            .filter(|s| s.id != me && s.kind != "connector" && s.kind != "group")
            .filter_map(|s| s.bounds.map(|b| (s.id, b)))
            .filter(|(_, b)| {
                x >= b[0] - 0.05
                    && x <= b[0] + b[2] + 0.05
                    && y >= b[1] - 0.05
                    && y <= b[1] + b[3] + 0.05
            })
            .min_by(|a, b| (a.1[2] * a.1[3]).total_cmp(&(b.1[2] * b.1[3])))
            .map(|(id, _)| id)
    };
    shapes
        .iter()
        .filter_map(|s| {
            let l = s.line?;
            let (from, to) = (hit(l[0], l[1], s.id), hit(l[2], l[3], s.id));
            // Both ends inside one shape: the line is part of that shape's drawing, not a link.
            let to = to.filter(|t| Some(*t) != from);
            (from.is_some() || to.is_some()).then_some(VConnection {
                page: ordinal,
                connector: s.id,
                from,
                to,
            })
        })
        .collect()
}

pub fn pages(doc: &Value) -> Vec<VPage> {
    let mut out = vec![];
    for (i, p) in page_list(doc).into_iter().enumerate() {
        let ordinal = i + 1;
        let name = p
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("Page-{ordinal}"));
        let (w, h) = (
            f(p, "width_in").unwrap_or(8.5),
            f(p, "height_in").unwrap_or(11.0),
        );
        let mut shapes = vec![];
        for s in p
            .get("shapes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            walk(&mut shapes, (ordinal, &name), s, None, (0.0, 0.0), h, 0);
        }
        let connections = infer_connections(ordinal, &shapes);
        out.push(VPage {
            ordinal,
            name,
            background: p
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            width: w,
            height: h,
            shapes,
            connections,
            source_index: i,
        });
    }
    out
}

fn n(v: f64) -> String {
    format!("{:.2}", v * PX)
}

/// One shape's geometry sections as SVG paths, in page coordinates. Fills go to `fills` (painted
/// first) and strokes/text to `svg`, so large filled areas never hide lines or labels. `xf` carries
/// the ancestors' rotations.
fn draw_shape(
    fills: &mut String,
    svg: &mut String,
    shape: &Value,
    origin: (f64, f64),
    parent_h: f64,
    xf: &str,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    let Some((x0, y0, w, h)) = frame(shape, origin, parent_h) else {
        return;
    };
    let tx = |x: f64| x0 + x;
    let ty = |y: f64| y0 + (h - y);
    let angle = shape
        .get("xform")
        .and_then(|x| f(x, "angle"))
        .unwrap_or(0.0);
    let own = if angle.abs() > 1e-6 {
        let x = shape.get("xform").unwrap();
        let (px, py) = (
            x0 + f(x, "pin_loc_x").unwrap_or(w / 2.0),
            y0 + h - f(x, "pin_loc_y").unwrap_or(h / 2.0),
        );
        format!(
            "{xf} rotate({:.3} {} {})",
            -angle.to_degrees(),
            n(px),
            n(py)
        )
        .trim()
        .to_string()
    } else {
        xf.to_string()
    };
    let tf = if own.is_empty() {
        String::new()
    } else {
        format!(" transform=\"{own}\"")
    };
    let stroke = shape
        .get("line")
        .filter(|l| l.get("pattern").and_then(Value::as_u64).unwrap_or(1) != 0);
    let stroke_col = stroke
        .and_then(|l| l.get("colour"))
        .and_then(Value::as_str)
        .filter(|c| c.len() == 7)
        .unwrap_or("#000000");
    let sw = stroke
        .and_then(|l| f(l, "stroke_width"))
        .map(|w| (w * PX).max(0.75))
        .unwrap_or(1.0);
    let fill = shape
        .get("fill")
        .filter(|v| v.get("pattern").and_then(Value::as_u64).unwrap_or(0) != 0);
    let fill_col = fill
        .and_then(|v| v.get("foreground"))
        .and_then(Value::as_str)
        .filter(|c| c.len() == 7);
    for g in shape
        .get("geometry")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if g.get("no_show").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let mut d = String::new();
        let mut cur = (0.0, 0.0);
        let mut closed = false;
        let mut start = (0.0, 0.0);
        for e in g
            .get("elements")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (ex, ey) = (f(e, "x").unwrap_or(0.0), f(e, "y").unwrap_or(0.0));
            match e.get("cmd").and_then(Value::as_str).unwrap_or("") {
                "move" => {
                    let _ = write!(d, "M{} {} ", n(tx(ex)), n(ty(ey)));
                    start = (ex, ey);
                }
                "line" => {
                    let _ = write!(d, "L{} {} ", n(tx(ex)), n(ty(ey)));
                }
                "arc" => {
                    // Bow = distance from the chord midpoint to the arc; quadratic approximation.
                    let bow = f(e, "bow").unwrap_or(0.0);
                    let (mx, my) = ((cur.0 + ex) / 2.0, (cur.1 + ey) / 2.0);
                    let (dx, dy) = (ex - cur.0, ey - cur.1);
                    let len = (dx * dx + dy * dy).sqrt().max(1e-9);
                    let (cx, cy) = (mx + dy / len * bow * 2.0, my - dx / len * bow * 2.0);
                    let _ = write!(
                        d,
                        "Q{} {} {} {} ",
                        n(tx(cx)),
                        n(ty(cy)),
                        n(tx(ex)),
                        n(ty(ey))
                    );
                }
                "ellipse-arc" => {
                    let (x2, y2) = (f(e, "x2").unwrap_or(ex), f(e, "y2").unwrap_or(ey));
                    let (cx, cy) = (2.0 * x2 - (cur.0 + ex) / 2.0, 2.0 * y2 - (cur.1 + ey) / 2.0);
                    let _ = write!(
                        d,
                        "Q{} {} {} {} ",
                        n(tx(cx)),
                        n(ty(cy)),
                        n(tx(ex)),
                        n(ty(ey))
                    );
                }
                "ellipse" => {
                    let (cx, cy) = (f(e, "cx").unwrap_or(0.0), f(e, "cy").unwrap_or(0.0));
                    let rx = (cx - f(e, "x_left").unwrap_or(cx))
                        .abs()
                        .max((cy - f(e, "y_left").unwrap_or(cy)).abs());
                    let ry = (cy - f(e, "y_top").unwrap_or(cy))
                        .abs()
                        .max((cx - f(e, "x_top").unwrap_or(cx)).abs());
                    let _ = write!(
                        d,
                        "M{} {} A{} {} 0 1 0 {} {} A{} {} 0 1 0 {} {} Z ",
                        n(tx(cx - rx)),
                        n(ty(cy)),
                        n(rx),
                        n(ry),
                        n(tx(cx + rx)),
                        n(ty(cy)),
                        n(rx),
                        n(ry),
                        n(tx(cx - rx)),
                        n(ty(cy))
                    );
                    closed = true;
                }
                "polyline" | "nurbs" => {
                    for p in e
                        .get("points")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if let (Some(px), Some(py)) = (
                            p.get(0).and_then(Value::as_f64),
                            p.get(1).and_then(Value::as_f64),
                        ) {
                            let _ = write!(d, "L{} {} ", n(tx(px)), n(ty(py)));
                        }
                    }
                    let _ = write!(d, "L{} {} ", n(tx(ex)), n(ty(ey)));
                }
                "spline-start" | "spline-knot" => {
                    let _ = write!(d, "L{} {} ", n(tx(ex)), n(ty(ey)));
                }
                _ => continue,
            }
            cur = (ex, ey);
        }
        if d.is_empty() {
            continue;
        }
        closed |= (cur.0 - start.0).abs() < 1e-6 && (cur.1 - start.1).abs() < 1e-6;
        let no_fill = g.get("no_fill").and_then(Value::as_bool) == Some(true) || !closed;
        let no_line = g.get("no_line").and_then(Value::as_bool) == Some(true) || stroke.is_none();
        if let Some(c) = fill_col.filter(|_| !no_fill) {
            let _ = writeln!(
                fills,
                "<path d=\"{}\" fill=\"{c}\" stroke=\"none\"{tf}/>",
                d.trim()
            );
        }
        if !no_line {
            let _ = writeln!(
                svg,
                "<path d=\"{}\" fill=\"none\" stroke=\"{stroke_col}\" stroke-width=\"{sw:.2}\"{tf}/>",
                d.trim()
            );
        }
    }
    if let Some(text) = shape
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        let lines: Vec<&str> = text.lines().collect();
        let fs = 14.0;
        let top = (y0 + h / 2.0) * PX - fs * 1.2 * lines.len() as f64 / 2.0;
        let _ = write!(
            svg,
            "<text font-size=\"{fs}\" text-anchor=\"middle\" fill=\"#000000\"{tf}>"
        );
        for (i, l) in lines.iter().enumerate() {
            let _ = write!(
                svg,
                "<tspan x=\"{}\" y=\"{:.2}\">{}</tspan>",
                n(x0 + w / 2.0),
                top + fs * (1.2 * i as f64 + 0.95),
                escape(l)
            );
        }
        svg.push_str("</text>\n");
    }
    for c in shape
        .get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        draw_shape(fills, svg, c, (x0, y0), h, &own, depth + 1);
    }
}

/// Page-canvas SVG drawn from the shapes' geometry sections, text and fills.
pub fn page_svg(doc: &Value, page: &VPage) -> Result<String, FmtError> {
    let p = page_list(doc)
        .into_iter()
        .nth(page.source_index)
        .ok_or_else(|| FmtError::Args(format!("page {} not found", page.ordinal)))?;
    let (w, h) = (page.width * PX, page.height * PX);
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.2}\" height=\"{h:.2}\" viewBox=\"0 0 {w:.2} {h:.2}\" font-family=\"Arial, Helvetica, &apos;Liberation Sans&apos;, sans-serif\" stroke-linejoin=\"round\" stroke-linecap=\"round\">\n<rect width=\"{w:.2}\" height=\"{h:.2}\" fill=\"#ffffff\"/>\n"
    );
    let (mut fills, mut strokes) = (String::new(), String::new());
    for s in p
        .get("shapes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        draw_shape(&mut fills, &mut strokes, s, (0.0, 0.0), page.height, "", 0);
    }
    svg.push_str(&fills);
    svg.push_str(&strokes);
    svg.push_str("</svg>\n");
    Ok(svg)
}

pub fn export(doc: &Value, page: &VPage, out: &Path, args: &Value) -> Result<(), FmtError> {
    let svg = page_svg(doc, page)?;
    match formats::ext_of(out).as_str() {
        "svg" => std::fs::write(out, svg)?,
        "png" => {
            let width = args
                .get("width")
                .and_then(Value::as_u64)
                .unwrap_or(1600)
                .clamp(64, 8000) as u32;
            formats::render::svg_to_png(&svg, out, width)?;
        }
        other => {
            return Err(FmtError::Unsupported(format!(
                "vsd render to {other}; use svg or png (or convert to vsdx)"
            )));
        }
    }
    Ok(())
}

impl Format for Vsd {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        if !head.starts_with(&CFB_MAGIC) {
            return 0;
        }
        // "VisioDocument" stream name, UTF-16LE, in the directory.
        let needle: Vec<u8> = "VisioDocument"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        if head.windows(needle.len()).any(|w| w == needle.as_slice()) {
            return 95;
        }
        if INFO.extensions.contains(&formats::ext_of(path).as_str()) {
            70
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Edit => {
                json!({"type": "object", "description": "Not supported for legacy .vsd: convert to vsdx first, then edit the vsdx."})
            }
            Op::Convert => {
                let mut s = Vsdx.args_schema(op);
                s["description"] = json!(
                    "to = svg | png (per page, drawn from the shapes' geometry) | json | csv | drawio | vsdx (shapes re-drawn as rectangles/ellipses with text and fill, connectors as lines glued to the shapes they touch)."
                );
                s
            }
            _ => Vsdx.args_schema(op),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        Vsdx.inspect(ctx, path, args)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        Vsdx.query(ctx, path, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        Vsdx.render(ctx, path, args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        if to == "pdf" {
            return Err(FmtError::Unsupported(
                "vsd -> pdf; convert to vsdx first".into(),
            ));
        }
        Vsdx.convert(ctx, path, to, args)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        Vsdx.diff(ctx, a, b, args)
    }
}
