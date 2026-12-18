//! Schematic sheet renderer: one `.kicad_sch` sheet (with its embedded `lib_symbols`) → SVG in sheet millimetres,
//! KiCad's default colour theme on white. Draws symbol graphics (polylines, rectangles, circles, arcs, beziers, text,
//! pins with names and numbers) under each placement's rotation and mirror, wires, buses, bus entries, junctions,
//! no-connects, local/global/hierarchical/directive labels, sheet boxes with sheet pins, free text and graphics, and
//! the page frame with its title block. PNG output goes through `formats::render::svg_to_png` (resvg).

use super::place;
use crate::kicad_pcb::BBox;
use crate::sexpr::Node;
use crate::{arc3_svg, f, xml};
use std::collections::HashMap;
use std::fmt::Write as _;

const BG: &str = "#FFFFFF";
const C_WIRE: &str = "#009600";
const C_BUS: &str = "#0000C8";
const C_JUNCTION: &str = "#009600";
const C_BODY: &str = "#840000";
const C_BODY_BG: &str = "#FFFFC2";
const C_PIN: &str = "#840000";
const C_PIN_NUM: &str = "#A90000";
const C_PIN_NAME: &str = "#006464";
const C_REF: &str = "#006464";
const C_VALUE: &str = "#006464";
const C_FIELD: &str = "#840084";
const C_LABEL: &str = "#000000";
const C_GLABEL: &str = "#840000";
const C_HLABEL: &str = "#7E5100";
const C_NOCONNECT: &str = "#0000C8";
const C_SHEET: &str = "#840084";
const C_SHEET_NAME: &str = "#006464";
const C_SHEET_FILE: &str = "#724200";
const C_NOTE: &str = "#0000C2";
const C_FRAME: &str = "#840000";
const C_DNP: &str = "#DC0000";
const FONT: &str = "DejaVu Sans, Arial, Helvetica, sans-serif";
/// Thinnest stroke drawn (mm), so 0.15 mm KiCad lines stay visible at page scale.
const MIN_W: f64 = 0.18;

/// What to draw around the sheet content.
pub(super) struct Opts {
    pub page_frame: bool,
    /// Sheet path shown in the title block ("/" or "/amp/").
    pub sheet_path: String,
    pub file_name: String,
    pub page: String,
    pub pages: usize,
}

/// A placed symbol as drawn: its sheet-space body box (graphics and pins, not fields) for diff highlights.
#[derive(Clone, Debug)]
pub(super) struct Drawn {
    /// Shown reference (with the unit letter for multi-unit parts).
    pub reference: String,
    /// Reference designator without the unit letter.
    pub ref_base: String,
    pub at: (f64, f64, f64),
    pub mirror: String,
    pub bbox: BBox,
}

/// A rendered sheet before framing: SVG body, placed symbols, content extent and page size.
pub(super) struct Scene {
    body: String,
    pub symbols: Vec<Drawn>,
    pub content: BBox,
    pub page: (f64, f64),
}

pub(super) enum MarkShape {
    Box(BBox),
    Seg((f64, f64), (f64, f64)),
}

/// A diff highlight drawn on top of the sheet.
pub(super) struct Mark {
    pub shape: MarkShape,
    pub color: &'static str,
    pub label: String,
}

pub(super) const ADDED: &str = "#00B000";
pub(super) const REMOVED: &str = "#E00000";
pub(super) const CHANGED: &str = "#F0A000";

// ---------------------------------------------------------------------------------------------------------------
// Low-level writer

struct W {
    o: String,
    bb: BBox,
    /// Text variables (`${TITLE}`, `${#}`, ...) resolved in drawn text.
    vars: Vec<(String, String)>,
}

#[derive(Clone, Copy)]
struct Font {
    size: f64,
    bold: bool,
    italic: bool,
}

/// Text alignment: h = -1 start / 0 middle / 1 end; v = -1 top / 0 centre / 1 bottom (baseline at the anchor).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Align {
    vertical: bool,
    h: i8,
    v: i8,
}

impl W {
    fn line(&mut self, a: (f64, f64), b: (f64, f64), w: f64, color: &str, dash: &str) {
        self.bb.add(a);
        self.bb.add(b);
        let _ = write!(
            self.o,
            r#"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="{color}" stroke-width="{}" stroke-linecap="round"{dash}/>"#,
            f(a.0),
            f(a.1),
            f(b.0),
            f(b.1),
            f(w.max(MIN_W))
        );
    }

    fn poly(
        &mut self,
        pts: &[(f64, f64)],
        closed: bool,
        w: f64,
        stroke: Option<&str>,
        fill: Option<&str>,
        dash: &str,
    ) {
        if pts.len() < 2 {
            return;
        }
        let mut d = String::new();
        for (i, p) in pts.iter().enumerate() {
            self.bb.add(*p);
            let _ = write!(
                d,
                "{}{} {}",
                if i == 0 { "M" } else { " L" },
                f(p.0),
                f(p.1)
            );
        }
        if closed {
            d.push_str(" Z");
        }
        self.path(&d, w, stroke, fill, dash);
    }

    fn path(&mut self, d: &str, w: f64, stroke: Option<&str>, fill: Option<&str>, dash: &str) {
        let _ = write!(
            self.o,
            r#"<path d="{d}" fill="{}" stroke="{}" stroke-width="{}" stroke-linejoin="round" stroke-linecap="round"{dash}/>"#,
            fill.unwrap_or("none"),
            stroke.unwrap_or("none"),
            f(w.max(MIN_W))
        );
    }

    fn circle(&mut self, c: (f64, f64), r: f64, w: f64, stroke: Option<&str>, fill: Option<&str>) {
        self.bb.add_r(c, r);
        let _ = write!(
            self.o,
            r#"<circle cx="{}" cy="{}" r="{}" fill="{}" stroke="{}" stroke-width="{}"/>"#,
            f(c.0),
            f(c.1),
            f(r),
            fill.unwrap_or("none"),
            stroke.unwrap_or("none"),
            f(w.max(MIN_W))
        );
    }

    /// Text anchored at `p`. Vertical text reads bottom-to-top (KiCad never draws upside-down text).
    fn text(&mut self, s: &str, p: (f64, f64), a: Align, font: Font, color: &str) {
        let resolved;
        let s = if s.contains("${") {
            let mut t = s.to_string();
            for (k, v) in &self.vars {
                t = t.replace(&format!("${{{k}}}"), v);
            }
            resolved = t;
            resolved.as_str()
        } else {
            s
        };
        let s = s.trim_end_matches('\n');
        if s.is_empty() || font.size <= 0.0 {
            return;
        }
        let lines: Vec<&str> = s.split('\n').collect();
        let n = lines.len() as f64;
        let size = font.size;
        let ls = size * 1.62;
        let block = size + (n - 1.0) * ls;
        let first = match a.v {
            -1 => size,
            0 => size - block / 2.0,
            _ => -(n - 1.0) * ls,
        };
        // Extent estimate (text-local), for the content box.
        let wmax = lines
            .iter()
            .map(|l| text_width(l, size))
            .fold(0.0, f64::max);
        let x0 = match a.h {
            -1 => 0.0,
            0 => -wmax / 2.0,
            _ => -wmax,
        };
        let y0 = first - size;
        for (lx, ly) in [(x0, y0), (x0 + wmax, y0 + block)] {
            let q = if a.vertical {
                (p.0 + ly, p.1 - lx)
            } else {
                (p.0 + lx, p.1 + ly)
            };
            self.bb.add(q);
        }
        let anchor = match a.h {
            -1 => "start",
            0 => "middle",
            _ => "end",
        };
        let rot = if a.vertical { " rotate(-90)" } else { "" };
        let _ = write!(
            self.o,
            r#"<text transform="translate({} {}){rot}" font-family="{FONT}" font-size="{}" text-anchor="{anchor}" fill="{color}"{}{}>"#,
            f(p.0),
            f(p.1),
            f(size * 1.36),
            if font.bold {
                r#" font-weight="bold""#
            } else {
                ""
            },
            if font.italic {
                r#" font-style="italic""#
            } else {
                ""
            },
        );
        for (i, l) in lines.iter().enumerate() {
            let _ = write!(
                self.o,
                r#"<tspan x="0" y="{}">{}</tspan>"#,
                f(first + i as f64 * ls),
                markup(l)
            );
        }
        self.o.push_str("</text>");
    }
}

/// Rough advance width of KiCad text of glyph height `size` (mm), for extents and label boxes.
fn text_width(s: &str, size: f64) -> f64 {
    let plain = markup_plain(s);
    plain
        .chars()
        .map(|c| match c {
            'i' | 'l' | 'j' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | 'I' | ' ' => 0.45,
            'm' | 'w' | 'M' | 'W' => 1.15,
            c if c.is_ascii_uppercase() || c.is_ascii_digit() => 0.9,
            _ => 0.78,
        })
        .sum::<f64>()
        * size
}

/// KiCad text-variable escapes to plain characters.
fn unescape(s: &str) -> String {
    s.replace("{slash}", "/")
        .replace("{backslash}", "\\")
        .replace("{dblquote}", "\"")
        .replace("{quote}", "'")
        .replace("{lt}", "<")
        .replace("{gt}", ">")
        .replace("{colon}", ":")
        .replace("{tab}", "    ")
        .replace("{brl}", "{")
        .replace("{brr}", "}")
}

/// Text with KiCad markup (`~{overbar}`, `_{sub}`, `^{super}`) stripped to its characters.
fn markup_plain(s: &str) -> String {
    let mut o = String::new();
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < b.len() {
        if matches!(b[i], '~' | '_' | '^') && b.get(i + 1) == Some(&'{') {
            if let Some(end) = b[i + 2..].iter().position(|&c| c == '}') {
                o.extend(&b[i + 2..i + 2 + end]);
                i += end + 3;
                continue;
            }
        }
        o.push(b[i]);
        i += 1;
    }
    unescape(&o)
}

/// Text with KiCad markup → escaped SVG tspans (overbar, subscript, superscript).
fn markup(s: &str) -> String {
    let mut o = String::new();
    let b: Vec<char> = s.chars().collect();
    let mut plain = String::new();
    let mut i = 0;
    while i < b.len() {
        if matches!(b[i], '~' | '_' | '^') && b.get(i + 1) == Some(&'{') {
            if let Some(end) = b[i + 2..].iter().position(|&c| c == '}') {
                o.push_str(&xml(&unescape(&plain)));
                plain.clear();
                let inner: String = b[i + 2..i + 2 + end].iter().collect();
                let attr = match b[i] {
                    '~' => r#"text-decoration="overline""#,
                    '_' => r#"baseline-shift="sub" font-size="75%""#,
                    _ => r#"baseline-shift="super" font-size="75%""#,
                };
                let _ = write!(o, "<tspan {attr}>{}</tspan>", xml(&unescape(&inner)));
                i += end + 3;
                continue;
            }
        }
        plain.push(b[i]);
        i += 1;
    }
    o.push_str(&xml(&unescape(&plain)));
    o
}

// ---------------------------------------------------------------------------------------------------------------
// Style parsing

fn color_of(n: Option<&Node>) -> Option<String> {
    let c = n?;
    let (r, g, b, a) = (
        c.f64_at(1)?,
        c.f64_at(2)?,
        c.f64_at(3)?,
        c.f64_at(4).unwrap_or(1.0),
    );
    if a <= 0.0 {
        return None;
    }
    Some(format!(
        "rgba({},{},{},{})",
        r.round() as u8,
        g.round() as u8,
        b.round() as u8,
        f(a.min(1.0))
    ))
}

/// `(stroke (width w) (type t) (color r g b a))` → (width, explicit colour, dash attribute).
fn stroke_of(n: &Node, default_w: f64) -> (f64, Option<String>, String) {
    let Some(s) = n.get("stroke") else {
        return (default_w, None, String::new());
    };
    let w = s.val_f64("width").filter(|w| *w > 0.0).unwrap_or(default_w);
    let dash = match s.val("type") {
        Some("dash") => format!(
            r#" stroke-dasharray="{} {}""#,
            f(w * 5.0 + 0.5),
            f(w * 3.0 + 0.3)
        ),
        Some("dot") => format!(r#" stroke-dasharray="{} {}""#, f(0.01), f(w * 2.5 + 0.3)),
        Some("dash_dot") => format!(
            r#" stroke-dasharray="{} {} {} {}""#,
            f(w * 5.0 + 0.5),
            f(w * 2.5 + 0.3),
            f(0.01),
            f(w * 2.5 + 0.3)
        ),
        Some("dash_dot_dot") => format!(
            r#" stroke-dasharray="{} {} {} {} {} {}""#,
            f(w * 5.0 + 0.5),
            f(w * 2.5 + 0.3),
            f(0.01),
            f(w * 2.5 + 0.3),
            f(0.01),
            f(w * 2.5 + 0.3)
        ),
        _ => String::new(),
    };
    (w, color_of(s.get("color")), dash)
}

/// `(fill (type none|outline|background|color) (color ...))` → fill colour.
fn fill_of(n: &Node, outline: &str, background: &str) -> Option<String> {
    let fl = n.get("fill")?;
    match fl.val("type") {
        Some("outline") => Some(outline.to_string()),
        Some("background") => Some(background.to_string()),
        Some("color") => color_of(fl.get("color")),
        // KiCad 7+ sheet-level shapes: `(fill (color ...))` without a type.
        None => color_of(fl.get("color")),
        _ => None,
    }
}

/// `(effects (font (size h w) bold italic) (justify ...) hide)` → (font, h, v, hidden).
fn effects(n: &Node) -> (Font, i8, i8, bool) {
    let Some(e) = n.get("effects") else {
        return (
            Font {
                size: 1.27,
                bold: false,
                italic: false,
            },
            0,
            0,
            false,
        );
    };
    let font = e.get("font");
    let size = font
        .and_then(|ft| ft.get("size"))
        .and_then(|s| s.f64_at(1))
        .unwrap_or(1.27);
    let bold = font.is_some_and(|ft| ft.flag("bold"));
    let italic = font.is_some_and(|ft| ft.flag("italic"));
    let (mut h, mut v) = (0, 0);
    if let Some(j) = e.get("justify") {
        for it in j.items().iter().skip(1) {
            match it.atom() {
                Some("left") => h = -1,
                Some("right") => h = 1,
                Some("top") => v = -1,
                Some("bottom") => v = 1,
                _ => {}
            }
        }
    }
    (
        Font { size, bold, italic },
        h,
        v,
        e.flag("hide") || n.flag("hide"),
    )
}

fn sign(v: f64) -> i8 {
    if v > 1e-6 {
        1
    } else if v < -1e-6 {
        -1
    } else {
        0
    }
}

fn is_vertical(angle: f64) -> bool {
    let a = angle.rem_euclid(180.0);
    (a - 90.0).abs() < 1.0
}

/// Display alignment of a symbol field or library text: the text box (justified `jh`/`jv` at text angle `angle`)
/// is built in the symbol frame and carried through the placement's rotation/mirror, as KiCad does, then the
/// anchor's side of the transformed box gives the display alignment.
fn transformed_align(
    angle: f64,
    jh: i8,
    jv: i8,
    at: (f64, f64, f64),
    mirror: Option<&str>,
) -> Align {
    let c = (-(jh as f64), -(jv as f64));
    let t = angle.to_radians();
    let r = (
        c.0 * t.cos() + c.1 * t.sin(),
        -c.0 * t.sin() + c.1 * t.cos(),
    );
    // `place` maps library (Y-up) points; feed it the Y-down vector flipped back.
    let v = place((r.0, -r.1), (0.0, 0.0, at.2), mirror);
    let swaps = is_vertical(at.2);
    let vertical = is_vertical(angle) != swaps;
    let (dx, dy) = if vertical {
        ((0.0, -1.0), (1.0, 0.0))
    } else {
        ((1.0, 0.0), (0.0, 1.0))
    };
    let h = sign(-(v.0 * dx.0 + v.1 * dx.1));
    let vv = sign(-(v.0 * dy.0 + v.1 * dy.1));
    Align { vertical, h, v: vv }
}

// ---------------------------------------------------------------------------------------------------------------
// Library symbols

struct LibGfx<'a> {
    /// Unit/style sub-symbols (`Name_U_S`) or the symbol itself.
    parts: Vec<(u32, u32, &'a Node)>,
    pin_name_offset: f64,
    pin_names_hidden: bool,
    pin_numbers_hidden: bool,
    units: u32,
    power: bool,
}

fn lib_gfx<'a>(libs: &HashMap<&'a str, &'a Node>, key: &str) -> Option<LibGfx<'a>> {
    let node = *libs.get(key)?;
    let mut src = node;
    if let Some(parent) = node.val("extends") {
        let prefix = key
            .split_once(':')
            .map(|(l, _)| format!("{l}:"))
            .unwrap_or_default();
        if let Some(p) = libs
            .get(format!("{prefix}{parent}").as_str())
            .or_else(|| libs.get(parent))
        {
            src = p;
        }
    }
    let mut parts = vec![(0, 0, src)];
    let mut units = 1;
    for child in src.all("symbol") {
        let nm = child.str_at(1).unwrap_or("");
        let mut it = nm.rsplitn(3, '_');
        let s = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let u = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        units = units.max(u);
        parts.push((u, s, child));
    }
    let pn = src.get("pin_names").or_else(|| node.get("pin_names"));
    let pnum = src.get("pin_numbers").or_else(|| node.get("pin_numbers"));
    Some(LibGfx {
        parts,
        pin_name_offset: pn.and_then(|p| p.val_f64("offset")).unwrap_or(0.508),
        pin_names_hidden: pn.is_some_and(|p| p.flag("hide")),
        pin_numbers_hidden: pnum.is_some_and(|p| p.flag("hide")),
        units,
        power: node.get("power").is_some() || src.get("power").is_some(),
    })
}

/// Unit number → KiCad unit suffix (1 → "A", 27 → "AA").
fn unit_suffix(u: u32) -> String {
    let mut u = u.max(1);
    let mut s = Vec::new();
    while u > 0 {
        u -= 1;
        s.push((b'A' + (u % 26) as u8) as char);
        u /= 26;
    }
    s.iter().rev().collect()
}

fn pts_of(n: &Node) -> Vec<(f64, f64)> {
    n.get("pts")
        .map(|p| {
            p.all("xy")
                .filter_map(|xy| Some((xy.f64_at(1)?, xy.f64_at(2)?)))
                .collect()
        })
        .unwrap_or_default()
}

/// Shared shape drawing for library graphics (points through `tf`) and sheet-level graphics (identity).
fn draw_shape(
    w: &mut W,
    n: &Node,
    tf: &dyn Fn((f64, f64)) -> (f64, f64),
    stroke_c: &str,
    fill_outline: &str,
    fill_bg: &str,
    default_w: f64,
) {
    let (sw, sc, dash) = stroke_of(n, default_w);
    let sc = sc.unwrap_or_else(|| stroke_c.to_string());
    let fill = fill_of(n, &sc, fill_bg).map(|c| if c == fill_outline { sc.clone() } else { c });
    let fill = fill.as_deref();
    match n.head() {
        Some("polyline") => {
            let pts: Vec<(f64, f64)> = pts_of(n).into_iter().map(tf).collect();
            let closed = fill.is_some() && pts.len() > 2;
            w.poly(&pts, closed, sw, Some(&sc), fill, &dash);
        }
        Some("rectangle") => {
            let (Some(a), Some(b)) = (n.xy("start"), n.xy("end")) else {
                return;
            };
            let pts: Vec<(f64, f64)> = [(a.0, a.1), (b.0, a.1), (b.0, b.1), (a.0, b.1)]
                .into_iter()
                .map(tf)
                .collect();
            w.poly(&pts, true, sw, Some(&sc), fill, &dash);
        }
        Some("circle") => {
            let (Some(c), Some(r)) = (n.xy("center"), n.val_f64("radius")) else {
                return;
            };
            w.circle(tf(c), r, sw, Some(&sc), fill);
        }
        Some("arc") => {
            let (Some(a), Some(m), Some(b)) = (n.xy("start"), n.xy("mid"), n.xy("end")) else {
                return;
            };
            let (a, m, b) = (tf(a), tf(m), tf(b));
            w.bb.add(a);
            w.bb.add(m);
            w.bb.add(b);
            let d = match arc3_svg(a, m, b) {
                Some(seg) => format!("M{} {} {seg}", f(a.0), f(a.1)),
                None => format!("M{} {} L{} {}", f(a.0), f(a.1), f(b.0), f(b.1)),
            };
            let fill = fill.map(|c| c.to_string());
            w.path(&d, sw, Some(&sc), fill.as_deref(), &dash);
        }
        Some("bezier") => {
            let p: Vec<(f64, f64)> = pts_of(n).into_iter().map(tf).collect();
            if p.len() == 4 {
                for q in &p {
                    w.bb.add(*q);
                }
                let d = format!(
                    "M{} {} C{} {} {} {} {} {}",
                    f(p[0].0),
                    f(p[0].1),
                    f(p[1].0),
                    f(p[1].1),
                    f(p[2].0),
                    f(p[2].1),
                    f(p[3].0),
                    f(p[3].1)
                );
                w.path(&d, sw, Some(&sc), fill, &dash);
            }
        }
        _ => {}
    }
}

/// Pin line plus its graphic style marker, from connection point `s` to body end `e`.
fn draw_pin_line(w: &mut W, s: (f64, f64), e: (f64, f64), style: &str) {
    let len = ((e.0 - s.0).powi(2) + (e.1 - s.1).powi(2)).sqrt();
    if len < 1e-9 {
        return;
    }
    let d = ((e.0 - s.0) / len, (e.1 - s.1) / len);
    let nrm = (-d.1, d.0);
    let pw = 0.1524;
    let r = 0.635_f64.min(len / 2.0);
    let inverted = style.contains("inverted");
    let end = if inverted {
        (e.0 - d.0 * 2.0 * r, e.1 - d.1 * 2.0 * r)
    } else {
        e
    };
    w.line(s, end, pw, C_PIN, "");
    if inverted {
        w.circle((e.0 - d.0 * r, e.1 - d.1 * r), r, pw, Some(C_PIN), None);
    }
    if style.contains("clock") {
        let c = 0.635;
        let pts = [
            (e.0 + nrm.0 * c, e.1 + nrm.1 * c),
            (e.0 + d.0 * c, e.1 + d.1 * c),
            (e.0 - nrm.0 * c, e.1 - nrm.1 * c),
        ];
        w.poly(&pts, false, pw, Some(C_PIN), None, "");
    }
    if style.ends_with("_low") || style == "edge_clock_high" {
        // Active-low wedge outside the body: up from the body edge, back down to the pin line.
        let c = 0.635;
        let pts = [
            e,
            (
                e.0 + nrm.0 * c - d.0 * 2.0 * c,
                e.1 + nrm.1 * c - d.1 * 2.0 * c,
            ),
            (e.0 - d.0 * 2.0 * c, e.1 - d.1 * 2.0 * c),
        ];
        w.poly(&pts, false, pw, Some(C_PIN), None, "");
    }
    if style == "non_logic" {
        let c = 0.635;
        w.line((s.0 - c, s.1 - c), (s.0 + c, s.1 + c), pw, C_PIN, "");
        w.line((s.0 - c, s.1 + c), (s.0 + c, s.1 - c), pw, C_PIN, "");
    }
}

fn draw_symbol(
    w: &mut W,
    item: &Node,
    libs: &HashMap<&str, &Node>,
    refs: &HashMap<String, String>,
) -> Option<Drawn> {
    let lib_id = item.val("lib_id").unwrap_or("");
    let key = item.val("lib_name").unwrap_or(lib_id);
    let at = item.at()?;
    let mirror = item.val("mirror");
    let unit = item
        .val("unit")
        .and_then(|u| u.parse().ok())
        .unwrap_or(1u32);
    let style = item
        .val("convert")
        .or_else(|| item.val("body_style"))
        .and_then(|u| u.parse().ok())
        .unwrap_or(1u32);
    let uuid = item.val("uuid").unwrap_or("").to_string();
    let ref_base = refs
        .get(&uuid)
        .cloned()
        .unwrap_or_else(|| item.property("Reference").unwrap_or("?").to_string());
    let mut reference = ref_base.clone();
    let tf = |p: (f64, f64)| place(p, at, mirror);
    let gfx = lib_gfx(libs, key);
    let outer = w.bb;
    w.bb = BBox::empty();
    if let Some(g) = &gfx {
        if g.units > 1 && !g.power {
            reference.push_str(&unit_suffix(unit));
        }
        let parts: Vec<&Node> = g
            .parts
            .iter()
            .filter(|(u, s, _)| (*u == 0 || *u == unit) && (*s == 0 || *s == style))
            .map(|(_, _, n)| *n)
            .collect();
        // Fills first so outlines and pins stay on top.
        for pass in 0..2 {
            for part in &parts {
                for n in part.items() {
                    let is_bg = n.get("fill").and_then(|fl| fl.val("type")) == Some("background");
                    if (pass == 0) != is_bg {
                        continue;
                    }
                    draw_shape(w, n, &tf, C_BODY, C_BODY, C_BODY_BG, 0.254);
                }
            }
        }
        for part in &parts {
            for n in part.items() {
                match n.head() {
                    Some("pin") => draw_lib_pin(w, n, g, at, mirror),
                    Some("text") => {
                        let (font, jh, jv, hidden) = effects(n);
                        let Some((x, y, ang)) = n.at() else { continue };
                        if hidden {
                            continue;
                        }
                        let a = transformed_align(ang, jh, jv, at, mirror);
                        w.text(n.str_at(1).unwrap_or(""), tf((x, y)), a, font, C_BODY);
                    }
                    Some("text_box") => draw_text_box(w, n, &tf, C_BODY),
                    _ => {}
                }
            }
        }
    } else {
        // Unknown symbol: a dashed placeholder box so the placement stays visible.
        let b = 2.54;
        w.poly(
            &[
                (at.0 - b, at.1 - b),
                (at.0 + b, at.1 - b),
                (at.0 + b, at.1 + b),
                (at.0 - b, at.1 + b),
            ],
            true,
            0.2,
            Some(C_BODY),
            None,
            r#" stroke-dasharray="0.6 0.4""#,
        );
    }
    let body = std::mem::replace(&mut w.bb, outer);
    w.bb.union(&body);
    let dnp = item.val("dnp") == Some("yes");
    // Fields.
    for p in item.all("property") {
        let (font, jh, jv, hidden) = effects(p);
        let (Some(name), Some(val), Some((x, y, ang))) = (p.str_at(1), p.str_at(2), p.at()) else {
            continue;
        };
        if hidden || val.is_empty() || val == "~" {
            continue;
        }
        let shown = match name {
            "Reference" => reference.clone(),
            _ if p
                .get("show_name")
                .is_some_and(|s| s.str_at(1).is_none_or(|v| v == "yes")) =>
            {
                format!("{name}: {val}")
            }
            _ => val.to_string(),
        };
        let color = match name {
            "Reference" => C_REF,
            "Value" => C_VALUE,
            _ => C_FIELD,
        };
        let a = transformed_align(ang, jh, jv, at, mirror);
        w.text(&shown, (x, y), a, font, color);
    }
    if dnp && body.valid() {
        let m = 0.3;
        w.line(
            (body.min.0 - m, body.min.1 - m),
            (body.max.0 + m, body.max.1 + m),
            0.4,
            C_DNP,
            "",
        );
        w.line(
            (body.min.0 - m, body.max.1 + m),
            (body.max.0 + m, body.min.1 - m),
            0.4,
            C_DNP,
            "",
        );
    }
    Some(Drawn {
        reference,
        ref_base,
        at,
        mirror: mirror.unwrap_or("").to_string(),
        bbox: if body.valid() {
            body
        } else {
            BBox {
                min: (at.0 - 1.27, at.1 - 1.27),
                max: (at.0 + 1.27, at.1 + 1.27),
            }
        },
    })
}

fn draw_lib_pin(w: &mut W, n: &Node, g: &LibGfx, at: (f64, f64, f64), mirror: Option<&str>) {
    if n.flag("hide") {
        return;
    }
    let Some((x, y, ang)) = n.at() else { return };
    let len = n.val_f64("length").unwrap_or(2.54);
    let t = ang.to_radians();
    let s = place((x, y), at, mirror);
    let e = place((x + len * t.cos(), y + len * t.sin()), at, mirror);
    draw_pin_line(w, s, e, n.str_at(2).unwrap_or("line"));
    let l = ((e.0 - s.0).powi(2) + (e.1 - s.1).powi(2)).sqrt().max(1e-9);
    let d = ((e.0 - s.0) / l, (e.1 - s.1) / l);
    let vertical = d.1.abs() > d.0.abs();
    let mid = ((s.0 + e.0) / 2.0, (s.1 + e.1) / 2.0);
    let text_of = |k: &str| {
        n.get(k)
            .map(|t| (t.str_at(1).unwrap_or("").to_string(), effects(t)))
    };
    let name = text_of("name").filter(|(t, _)| !t.is_empty() && t != "~" && !g.pin_names_hidden);
    let number = text_of("number").filter(|(t, _)| !t.is_empty() && !g.pin_numbers_hidden);
    let gap = 0.254;
    // Text-local "above the pin line": -y horizontally, -x for vertical (rotated) text.
    let above = |m: (f64, f64), k: f64| {
        if vertical {
            (m.0 - k, m.1)
        } else {
            (m.0, m.1 - k)
        }
    };
    let below = |m: (f64, f64), k: f64| {
        if vertical {
            (m.0 + k, m.1)
        } else {
            (m.0, m.1 + k)
        }
    };
    if g.pin_name_offset > 0.0 {
        if let Some((t, (font, _, _, hidden))) = &name {
            if !hidden {
                let p = (e.0 + d.0 * g.pin_name_offset, e.1 + d.1 * g.pin_name_offset);
                let forward = if vertical { -d.1 > 0.0 } else { d.0 > 0.0 };
                w.text(
                    t,
                    p,
                    Align {
                        vertical,
                        h: if forward { -1 } else { 1 },
                        v: 0,
                    },
                    *font,
                    C_PIN_NAME,
                );
            }
        }
        if let Some((t, (font, _, _, hidden))) = &number {
            if !hidden {
                w.text(
                    t,
                    above(mid, gap),
                    Align {
                        vertical,
                        h: 0,
                        v: 1,
                    },
                    *font,
                    C_PIN_NUM,
                );
            }
        }
    } else {
        if let Some((t, (font, _, _, hidden))) = &name {
            if !hidden {
                w.text(
                    t,
                    above(mid, gap),
                    Align {
                        vertical,
                        h: 0,
                        v: 1,
                    },
                    *font,
                    C_PIN_NAME,
                );
            }
        }
        if let Some((t, (font, _, _, hidden))) = &number {
            if !hidden {
                w.text(
                    t,
                    below(mid, gap),
                    Align {
                        vertical,
                        h: 0,
                        v: -1,
                    },
                    *font,
                    C_PIN_NUM,
                );
            }
        }
    }
}

fn draw_text_box(w: &mut W, n: &Node, tf: &dyn Fn((f64, f64)) -> (f64, f64), color: &str) {
    let (font, _, _, hidden) = effects(n);
    let (a, b) = match (n.xy("start"), n.xy("end"), n.at(), n.xy("size")) {
        (Some(a), Some(b), _, _) => (a, b),
        (_, _, Some((x, y, _)), Some((sx, sy))) => ((x, y), (x + sx, y + sy)),
        _ => return,
    };
    let (a, b) = (tf(a), tf(b));
    let (sw, sc, dash) = stroke_of(n, 0.1524);
    let fill = fill_of(n, color, C_BODY_BG);
    let sc = sc.unwrap_or_else(|| color.to_string());
    let pts = [(a.0, a.1), (b.0, a.1), (b.0, b.1), (a.0, b.1)];
    let has_border = n
        .get("stroke")
        .and_then(|s| s.val_f64("width"))
        .is_none_or(|w| w >= 0.0);
    w.poly(
        &pts,
        true,
        sw,
        has_border.then_some(sc.as_str()),
        fill.as_deref(),
        &dash,
    );
    if !hidden {
        let m = n.val_f64("margins").unwrap_or(font.size * 0.4);
        let p = (a.0.min(b.0) + m, a.1.min(b.1) + m);
        w.text(
            n.str_at(1).unwrap_or(""),
            p,
            Align {
                vertical: false,
                h: -1,
                v: -1,
            },
            font,
            color,
        );
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Labels

/// Unit direction of a label at `angle` (0 → +x, 90 → up the sheet).
fn dir_of(angle: f64) -> (f64, f64) {
    let t = angle.to_radians();
    (
        (t.cos() * 1e6).round() / 1e6,
        (-t.sin() * 1e6).round() / 1e6,
    )
}

/// Text placed along `u` starting at `p` (readable: horizontal or bottom-to-top), centred across.
fn text_along(w: &mut W, s: &str, p: (f64, f64), u: (f64, f64), font: Font, color: &str) {
    let vertical = u.1.abs() > u.0.abs();
    let forward = if vertical { u.1 < 0.0 } else { u.0 > 0.0 };
    w.text(
        s,
        p,
        Align {
            vertical,
            h: if forward { -1 } else { 1 },
            v: 0,
        },
        font,
        color,
    );
}

fn flag_glyph(shape: &str, s: f64, reverse: bool) -> Vec<(f64, f64)> {
    let h = s / 2.0;
    let (tip_near, tip_far) = match shape {
        "input" => (true, false),
        "output" => (false, true),
        "bidirectional" | "tri_state" => (true, true),
        _ => (false, false),
    };
    let (tip_near, tip_far) = if reverse {
        (tip_far, tip_near)
    } else {
        (tip_near, tip_far)
    };
    let mut v = Vec::new();
    if tip_near {
        v.push((0.0, 0.0));
        v.push((h, -h));
    } else {
        v.push((0.0, -h));
    }
    if tip_far {
        v.push((s - h, -h));
        v.push((s, 0.0));
        v.push((s - h, h));
    } else {
        v.push((s, -h));
        v.push((s, h));
    }
    if tip_near {
        v.push((h, h));
    } else {
        v.push((0.0, h));
    }
    v
}

fn local_to_sheet(p: (f64, f64), u: (f64, f64), q: (f64, f64)) -> (f64, f64) {
    let n = (-u.1, u.0);
    (p.0 + u.0 * q.0 + n.0 * q.1, p.1 + u.1 * q.0 + n.1 * q.1)
}

fn draw_label(w: &mut W, n: &Node) {
    let Some((x, y, ang)) = n.at() else { return };
    let text = n.str_at(1).unwrap_or("");
    let (font, jh, jv, hidden) = effects(n);
    let p = (x, y);
    let u = dir_of(ang);
    match n.head() {
        Some("label") => {
            if hidden {
                return;
            }
            // Text sits just above the wire.
            let lift = font.size * 0.25;
            let vertical = is_vertical(ang);
            let q = if vertical {
                (p.0 - lift, p.1)
            } else {
                (p.0, p.1 - lift)
            };
            w.text(
                text,
                q,
                Align {
                    vertical,
                    h: if jh == 0 { -1 } else { jh },
                    v: if jv == 0 { 1 } else { jv },
                },
                font,
                C_LABEL,
            );
        }
        Some("global_label") => {
            let shape = n.val("shape").unwrap_or("passive");
            let hh = font.size * 0.85;
            let tw = text_width(text, font.size) + font.size * 0.9;
            let (tip_near, tip_far) = match shape {
                "input" => (true, false),
                "output" => (false, true),
                "bidirectional" | "tri_state" => (true, true),
                _ => (false, false),
            };
            let x0 = if tip_near { hh } else { 0.0 };
            let x1 = x0 + tw;
            let mut loc = Vec::new();
            if tip_near {
                loc.extend([(0.0, 0.0), (hh, -hh)]);
            } else {
                loc.push((0.0, -hh));
            }
            if tip_far {
                loc.extend([(x1, -hh), (x1 + hh, 0.0), (x1, hh)]);
            } else {
                loc.extend([(x1, -hh), (x1, hh)]);
            }
            loc.push(if tip_near { (hh, hh) } else { (0.0, hh) });
            let pts: Vec<(f64, f64)> = loc.into_iter().map(|q| local_to_sheet(p, u, q)).collect();
            w.poly(&pts, true, 0.1524, Some(C_GLABEL), None, "");
            let c = local_to_sheet(p, u, ((x0 + x1) / 2.0, 0.0));
            w.text(
                text,
                c,
                Align {
                    vertical: is_vertical(ang),
                    h: 0,
                    v: 0,
                },
                font,
                C_GLABEL,
            );
            // Visible fields keep their stored placement. Intersheet references need the other sheets' labels
            // and are left out.
            for prop in n
                .all("property")
                .filter(|p| p.str_at(1) != Some("Intersheetrefs"))
            {
                let (pf, pjh, pjv, ph) = effects(prop);
                if let (false, Some(v), Some((px, py, pa))) = (ph, prop.str_at(2), prop.at()) {
                    w.text(
                        v,
                        (px, py),
                        Align {
                            vertical: is_vertical(pa),
                            h: pjh,
                            v: pjv,
                        },
                        pf,
                        C_FIELD,
                    );
                }
            }
        }
        Some("hierarchical_label") => {
            let shape = n.val("shape").unwrap_or("passive");
            let s = font.size;
            let pts: Vec<(f64, f64)> = flag_glyph(shape, s, false)
                .into_iter()
                .map(|q| local_to_sheet(p, u, q))
                .collect();
            w.poly(&pts, true, 0.1524, Some(C_HLABEL), None, "");
            if !hidden {
                let tp = (p.0 + u.0 * s * 1.3, p.1 + u.1 * s * 1.3);
                text_along(w, text, tp, u, font, C_HLABEL);
            }
        }
        Some("directive_label") | Some("netclass_flag") => {
            let len = n.val_f64("length").unwrap_or(2.54);
            let tip = (p.0 + u.0 * len, p.1 + u.1 * len);
            w.line(p, tip, 0.1524, C_LABEL, "");
            let r = font.size * 0.4;
            match n.val("shape") {
                Some("dot") => w.circle(
                    (tip.0 + u.0 * r, tip.1 + u.1 * r),
                    r,
                    0.1524,
                    Some(C_LABEL),
                    Some(C_LABEL),
                ),
                Some("round") => w.circle(
                    (tip.0 + u.0 * r, tip.1 + u.1 * r),
                    r,
                    0.1524,
                    Some(C_LABEL),
                    None,
                ),
                Some("diamond") => {
                    let pts: Vec<(f64, f64)> = [(0.0, 0.0), (r, -r), (2.0 * r, 0.0), (r, r)]
                        .into_iter()
                        .map(|q| local_to_sheet(tip, u, q))
                        .collect();
                    w.poly(&pts, true, 0.1524, Some(C_LABEL), None, "");
                }
                _ => {
                    let pts: Vec<(f64, f64)> = [(0.0, -r * 1.5), (0.0, r * 1.5), (r * 1.5, 0.0)]
                        .into_iter()
                        .map(|q| local_to_sheet(tip, u, q))
                        .collect();
                    w.poly(&pts, true, 0.1524, Some(C_LABEL), None, "");
                }
            }
            for prop in n.all("property") {
                let (pf, pjh, pjv, ph) = effects(prop);
                if let (false, Some(v), Some((px, py, pa))) = (ph, prop.str_at(2), prop.at()) {
                    w.text(
                        v,
                        (px, py),
                        Align {
                            vertical: is_vertical(pa),
                            h: pjh,
                            v: pjv,
                        },
                        pf,
                        C_FIELD,
                    );
                }
            }
        }
        _ => {}
    }
}

fn draw_sheet(w: &mut W, n: &Node) {
    let (Some((x, y, _)), Some((sx, sy))) = (n.at(), n.xy("size")) else {
        return;
    };
    let (sw, sc, dash) = stroke_of(n, 0.1524);
    let sc = sc.unwrap_or_else(|| C_SHEET.to_string());
    let fill = n.get("fill").and_then(|fl| color_of(fl.get("color")));
    w.poly(
        &[(x, y), (x + sx, y), (x + sx, y + sy), (x, y + sy)],
        true,
        sw,
        Some(&sc),
        fill.as_deref(),
        &dash,
    );
    for p in n.all("property") {
        let (font, jh, jv, hidden) = effects(p);
        let (Some(k), Some(v), Some((px, py, pa))) = (p.str_at(1), p.str_at(2), p.at()) else {
            continue;
        };
        if hidden {
            continue;
        }
        let (shown, color) = match k {
            "Sheetname" | "Sheet name" => (v.to_string(), C_SHEET_NAME),
            "Sheetfile" | "Sheet file" => (format!("File: {v}"), C_SHEET_FILE),
            _ => (v.to_string(), C_FIELD),
        };
        w.text(
            &shown,
            (px, py),
            Align {
                vertical: is_vertical(pa),
                h: jh,
                v: jv,
            },
            font,
            color,
        );
    }
    for pin in n.all("pin") {
        let (Some(name), Some((px, py, pa))) = (pin.str_at(1), pin.at()) else {
            continue;
        };
        let (font, _, _, hidden) = effects(pin);
        // The pin's angle points out of the box; the glyph and text go inward.
        let out = dir_of(pa);
        let inward = (-out.0, -out.1);
        let s = font.size;
        let shape = pin.str_at(2).unwrap_or("passive");
        let pts: Vec<(f64, f64)> = flag_glyph(shape, s, true)
            .into_iter()
            .map(|q| local_to_sheet((px, py), inward, q))
            .collect();
        w.poly(&pts, true, 0.1524, Some(C_HLABEL), None, "");
        if !hidden {
            let tp = (px + inward.0 * s * 1.3, py + inward.1 * s * 1.3);
            text_along(w, name, tp, inward, font, C_HLABEL);
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Page

/// Paper size (mm, landscape unless `portrait`).
pub(super) fn paper_size(root: &Node) -> (f64, f64) {
    let Some(p) = root.get("paper") else {
        return (297.0, 210.0);
    };
    let name = p.str_at(1).unwrap_or("A4");
    let (w, h) = match name {
        "A5" => (210.0, 148.0),
        "A4" => (297.0, 210.0),
        "A3" => (420.0, 297.0),
        "A2" => (594.0, 420.0),
        "A1" => (841.0, 594.0),
        "A0" => (1189.0, 841.0),
        "A" | "USLetter" => (279.4, 215.9),
        "B" | "USLedger" => (431.8, 279.4),
        "USLegal" => (355.6, 215.9),
        "C" => (558.8, 431.8),
        "D" => (863.6, 558.8),
        "E" => (1117.6, 863.6),
        "User" => (p.f64_at(2).unwrap_or(297.0), p.f64_at(3).unwrap_or(210.0)),
        _ => (297.0, 210.0),
    };
    if p.flag("portrait") && name != "User" {
        (h, w)
    } else {
        (w, h)
    }
}

fn draw_frame(w: &mut W, root: &Node, opts: &Opts, page: (f64, f64)) {
    let (pw, ph) = page;
    let m = 10.0;
    let strip = 2.0;
    let lw = 0.15;
    let small = Font {
        size: 1.27,
        bold: false,
        italic: false,
    };
    let rect = |w: &mut W, a: (f64, f64), b: (f64, f64)| {
        w.poly(
            &[a, (b.0, a.1), b, (a.0, b.1)],
            true,
            lw,
            Some(C_FRAME),
            None,
            "",
        )
    };
    rect(w, (m, m), (pw - m, ph - m));
    rect(w, (m + strip, m + strip), (pw - m - strip, ph - m - strip));
    // Grid references: columns numbered, rows lettered, every 50 mm.
    let step = 50.0;
    let cols = ((pw - 2.0 * m) / step).ceil() as usize;
    for i in 0..cols {
        let x0 = m + i as f64 * step;
        let x1 = (x0 + step).min(pw - m);
        if i > 0 {
            w.line((x0, m), (x0, m + strip), lw, C_FRAME, "");
            w.line((x0, ph - m - strip), (x0, ph - m), lw, C_FRAME, "");
        }
        let c = Align {
            vertical: false,
            h: 0,
            v: 0,
        };
        w.text(
            &(i + 1).to_string(),
            ((x0 + x1) / 2.0, m + strip / 2.0),
            c,
            small,
            C_FRAME,
        );
        w.text(
            &(i + 1).to_string(),
            ((x0 + x1) / 2.0, ph - m - strip / 2.0),
            c,
            small,
            C_FRAME,
        );
    }
    let rows = ((ph - 2.0 * m) / step).ceil() as usize;
    for i in 0..rows {
        let y0 = m + i as f64 * step;
        let y1 = (y0 + step).min(ph - m);
        if i > 0 {
            w.line((m, y0), (m + strip, y0), lw, C_FRAME, "");
            w.line((pw - m - strip, y0), (pw - m, y0), lw, C_FRAME, "");
        }
        let c = Align {
            vertical: false,
            h: 0,
            v: 0,
        };
        let letter = ((b'A' + (i % 26) as u8) as char).to_string();
        w.text(
            &letter,
            (m + strip / 2.0, (y0 + y1) / 2.0),
            c,
            small,
            C_FRAME,
        );
        w.text(
            &letter,
            (pw - m - strip / 2.0, (y0 + y1) / 2.0),
            c,
            small,
            C_FRAME,
        );
    }
    // Title block (KiCad default layout, simplified): bottom-right of the inner frame.
    let tb = root.get("title_block");
    let get = |k: &str| tb.and_then(|t| t.val(k)).unwrap_or("").to_string();
    let comment = |i: &str| {
        tb.and_then(|t| {
            t.all("comment")
                .find(|c| c.str_at(1) == Some(i))
                .and_then(|c| c.str_at(2))
        })
        .unwrap_or("")
        .to_string()
    };
    let x1 = pw - m - strip;
    let y1 = ph - m - strip;
    let x0 = x1 - 110.0;
    let rows_h = [4.0, 4.0, 4.0, 4.0, 6.0, 4.0, 4.0, 4.0];
    let total: f64 = rows_h.iter().sum();
    let y0 = y1 - total;
    rect(w, (x0, y0), (x1, y1));
    let mut y = y0;
    let tx = x0 + 1.0;
    let left = Align {
        vertical: false,
        h: -1,
        v: 0,
    };
    let company = get("company");
    let lines: [(String, Font); 8] = [
        (
            company,
            Font {
                size: 1.5,
                bold: true,
                italic: false,
            },
        ),
        (comment("1"), small),
        (comment("2"), small),
        (format!("Sheet: {}", opts.sheet_path), small),
        (
            format!("Title: {}", get("title")),
            Font {
                size: 2.0,
                bold: true,
                italic: false,
            },
        ),
        (format!("File: {}", opts.file_name), small),
        (
            format!(
                "Size: {}    Date: {}    Rev: {}",
                root.val("paper").unwrap_or("A4"),
                get("date"),
                get("rev")
            ),
            small,
        ),
        (format!("Id: {}/{}", opts.page, opts.pages), small),
    ];
    for (i, (t, font)) in lines.iter().enumerate() {
        if i > 0 {
            w.line((x0, y), (x1, y), lw, C_FRAME, "");
        }
        w.text(t, (tx, y + rows_h[i] / 2.0), left, *font, C_FRAME);
        y += rows_h[i];
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Sheet

/// Draw every item of one sheet file. `refs` maps placed-symbol UUIDs to their instance references in this sheet
/// instance (hierarchical designs); missing entries fall back to the Reference property.
pub(super) fn scene(root: &Node, refs: &HashMap<String, String>, opts: &Opts) -> Scene {
    let tb = root.get("title_block");
    let tbv = |k: &str| tb.and_then(|t| t.val(k)).unwrap_or("").to_string();
    let mut vars = vec![
        ("TITLE".to_string(), tbv("title")),
        ("REVISION".to_string(), tbv("rev")),
        ("DATE".to_string(), tbv("date")),
        ("COMPANY".to_string(), tbv("company")),
        ("SHEETPATH".to_string(), opts.sheet_path.clone()),
        (
            "SHEETNAME".to_string(),
            opts.sheet_path
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("Root")
                .to_string(),
        ),
        ("FILENAME".to_string(), opts.file_name.clone()),
        (
            "PAPER".to_string(),
            root.val("paper").unwrap_or("A4").to_string(),
        ),
        ("#".to_string(), opts.page.clone()),
        ("##".to_string(), opts.pages.to_string()),
    ];
    for c in tb.iter().flat_map(|t| t.all("comment")) {
        if let (Some(i), Some(v)) = (c.str_at(1), c.str_at(2)) {
            vars.push((format!("COMMENT{i}"), v.to_string()));
        }
    }
    let mut w = W {
        o: String::new(),
        bb: BBox::empty(),
        vars,
    };
    let libs: HashMap<&str, &Node> = root
        .get("lib_symbols")
        .map(|ls| {
            ls.all("symbol")
                .filter_map(|s| Some((s.str_at(1)?, s)))
                .collect()
        })
        .unwrap_or_default();
    let page = paper_size(root);
    let ident = |p: (f64, f64)| p;
    let mut symbols = Vec::new();
    // Draw order: sheet graphics and boxes, wires/buses, symbols, junctions/no-connects, labels, text.
    let items = root.items();
    for n in items {
        match n.head() {
            Some("polyline" | "rectangle" | "circle" | "arc" | "bezier") => {
                draw_shape(&mut w, n, &ident, C_NOTE, C_NOTE, C_BODY_BG, 0.1524)
            }
            Some("sheet") => draw_sheet(&mut w, n),
            Some("image") => {
                // Bitmaps are not decoded; mark their position.
                if let Some((x, y, _)) = n.at() {
                    let s = 2.54;
                    w.poly(
                        &[
                            (x - s, y - s),
                            (x + s, y - s),
                            (x + s, y + s),
                            (x - s, y + s),
                        ],
                        true,
                        0.1,
                        Some("#A0A0A0"),
                        None,
                        r#" stroke-dasharray="0.5 0.5""#,
                    );
                }
            }
            _ => {}
        }
    }
    for n in items {
        match n.head() {
            Some("wire") => {
                let (sw, sc, dash) = stroke_of(n, 0.1524);
                let pts = pts_of(n);
                w.poly(
                    &pts,
                    false,
                    sw,
                    Some(sc.as_deref().unwrap_or(C_WIRE)),
                    None,
                    &dash,
                );
            }
            Some("bus") => {
                let (sw, sc, dash) = stroke_of(n, 0.3048);
                let pts = pts_of(n);
                w.poly(
                    &pts,
                    false,
                    sw.max(0.3),
                    Some(sc.as_deref().unwrap_or(C_BUS)),
                    None,
                    &dash,
                );
            }
            Some("bus_entry") => {
                if let (Some((x, y, _)), Some((dx, dy))) = (n.at(), n.xy("size")) {
                    let (sw, sc, _) = stroke_of(n, 0.1524);
                    w.line(
                        (x, y),
                        (x + dx, y + dy),
                        sw,
                        sc.as_deref().unwrap_or(C_WIRE),
                        "",
                    );
                }
            }
            _ => {}
        }
    }
    for n in items.iter().filter(|n| n.is("symbol")) {
        if let Some(d) = draw_symbol(&mut w, n, &libs, refs) {
            symbols.push(d);
        }
    }
    for n in items {
        match n.head() {
            Some("junction") => {
                if let Some((x, y, _)) = n.at() {
                    let d = n.val_f64("diameter").filter(|d| *d > 0.0).unwrap_or(0.9144);
                    let c = color_of(n.get("color")).unwrap_or_else(|| C_JUNCTION.to_string());
                    w.circle((x, y), d / 2.0, 0.0, None, Some(&c));
                }
            }
            Some("no_connect") => {
                if let Some((x, y, _)) = n.at() {
                    let s = 0.635;
                    w.line((x - s, y - s), (x + s, y + s), 0.1524, C_NOCONNECT, "");
                    w.line((x - s, y + s), (x + s, y - s), 0.1524, C_NOCONNECT, "");
                }
            }
            Some(
                "label" | "global_label" | "hierarchical_label" | "directive_label"
                | "netclass_flag",
            ) => draw_label(&mut w, n),
            Some("text") => {
                let (font, jh, jv, hidden) = effects(n);
                if let (false, Some((x, y, a))) = (hidden, n.at()) {
                    w.text(
                        n.str_at(1).unwrap_or(""),
                        (x, y),
                        Align {
                            vertical: is_vertical(a),
                            h: jh,
                            v: jv,
                        },
                        font,
                        C_NOTE,
                    );
                }
            }
            Some("text_box") => draw_text_box(&mut w, n, &ident, C_NOTE),
            _ => {}
        }
    }
    let content = w.bb;
    if opts.page_frame {
        draw_frame(&mut w, root, opts, page);
    }
    Scene {
        body: w.o,
        symbols,
        content,
        page,
    }
}

/// The default view box: the page (if framed) united with the content.
pub(super) fn view_box(sc: &Scene, page_frame: bool) -> BBox {
    let mut bb = sc.content;
    if page_frame {
        bb.add((0.0, 0.0));
        bb.add(sc.page);
    }
    if !bb.valid() {
        bb = BBox {
            min: (0.0, 0.0),
            max: sc.page,
        };
    }
    bb
}

/// Finish a scene into an SVG document over `frame` (sheet mm), with diff marks on top.
pub(super) fn svg(sc: &Scene, frame: BBox, page_frame: bool, marks: &[Mark]) -> String {
    let mut bb = frame;
    let m = if page_frame {
        2.0
    } else {
        (bb.w().max(bb.h()) * 0.03).max(2.0)
    };
    bb.min = (bb.min.0 - m, bb.min.1 - m);
    bb.max = (bb.max.0 + m, bb.max.1 + m);
    let mut o = String::with_capacity(sc.body.len() + 1024);
    let _ = write!(
        o,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{} {} {} {}" width="{}mm" height="{}mm"><rect x="{}" y="{}" width="{}" height="{}" fill="{BG}"/>"#,
        f(bb.min.0),
        f(bb.min.1),
        f(bb.w()),
        f(bb.h()),
        f(bb.w()),
        f(bb.h()),
        f(bb.min.0),
        f(bb.min.1),
        f(bb.w()),
        f(bb.h())
    );
    o.push_str(&sc.body);
    let sw = (bb.w().max(bb.h()) / 500.0).max(0.25);
    let fs = (bb.w().max(bb.h()) / 110.0).max(1.5);
    for mk in marks {
        match &mk.shape {
            MarkShape::Box(b) => {
                let pad = sw * 3.0;
                let _ = write!(
                    o,
                    r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{c}" fill-opacity="0.12" stroke="{c}" stroke-width="{}"/>"#,
                    f(b.min.0 - pad),
                    f(b.min.1 - pad),
                    f(b.w() + 2.0 * pad),
                    f(b.h() + 2.0 * pad),
                    f(sw),
                    c = mk.color
                );
                if !mk.label.is_empty() {
                    let _ = write!(
                        o,
                        r#"<text x="{}" y="{}" font-family="{FONT}" font-size="{}" font-weight="bold" fill="{}" stroke="{BG}" stroke-width="{}" paint-order="stroke">{}</text>"#,
                        f(b.min.0 - pad),
                        f(b.min.1 - pad - fs * 0.3),
                        f(fs),
                        mk.color,
                        f(fs * 0.15),
                        xml(&mk.label)
                    );
                }
            }
            MarkShape::Seg(a, b) => {
                let _ = write!(
                    o,
                    r#"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="{}" stroke-opacity="0.55" stroke-width="{}" stroke-linecap="round"/>"#,
                    f(a.0),
                    f(a.1),
                    f(b.0),
                    f(b.1),
                    mk.color,
                    f(sw * 3.0)
                );
            }
        }
    }
    o.push_str("</svg>");
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_alignment_follows_rotation_and_mirror() {
        // Left-justified horizontal field on an unrotated symbol: starts at the anchor.
        assert_eq!(
            transformed_align(0.0, -1, 0, (0.0, 0.0, 0.0), None),
            Align {
                vertical: false,
                h: -1,
                v: 0
            }
        );
        // Mirrored about the Y axis, the same field ends at the anchor.
        assert_eq!(
            transformed_align(0.0, -1, 0, (0.0, 0.0, 0.0), Some("y")),
            Align {
                vertical: false,
                h: 1,
                v: 0
            }
        );
        // Rotated 90°: a horizontal field turns vertical.
        assert!(transformed_align(0.0, -1, 0, (0.0, 0.0, 90.0), None).vertical);
        // Vertical field on a symbol rotated 90° reads horizontally again.
        assert!(!transformed_align(90.0, 0, 0, (0.0, 0.0, 90.0), None).vertical);
    }

    #[test]
    fn markup_and_units() {
        assert_eq!(markup_plain("~{RESET}/A{slash}B"), "RESET/A/B");
        assert!(markup("~{CS}").contains("overline"));
        assert_eq!(unit_suffix(1), "A");
        assert_eq!(unit_suffix(2), "B");
        assert_eq!(unit_suffix(27), "AA");
    }
}
