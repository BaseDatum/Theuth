//! Schematic piping isometric (SVG): true 30° isometric projection of the run, ISO-style symbols,
//! bore labels, BOM balloons and a BOM table.

use std::collections::HashMap;
use std::fmt::Write;

use crate::bom::{BomRow, bom};
use crate::geom::group_of;
use crate::model::{Component, P3, Pcf};

const W: f64 = 1600.0;
const DRAW_X0: f64 = 30.0;
const DRAW_X1: f64 = 1070.0;
const PANEL_X: f64 = 1090.0;
const INK: &str = "#1f2937";
const FONT: &str = "Helvetica, Arial, sans-serif";

/// Diff highlight colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Added,
    Removed,
    Changed,
}

impl Mark {
    fn color(self) -> &'static str {
        match self {
            Mark::Added => "#16a34a",
            Mark::Removed => "#dc2626",
            Mark::Changed => "#f59e0b",
        }
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n - 1).collect::<String>())
    }
}

/// Isometric projection of a millimetre point: east → down-right, north → up-right, up → up.
fn iso(p: P3) -> (f64, f64) {
    let c = 30f64.to_radians().cos();
    let s = 30f64.to_radians().sin();
    ((p[0] + p[1]) * c, (p[0] - p[1]) * s - p[2])
}

struct View {
    k: f64,
    ox: f64,
    oy: f64,
    mm: f64,
}

impl View {
    fn pt(&self, p: P3) -> (f64, f64) {
        let (x, y) = iso([p[0] * self.mm, p[1] * self.mm, p[2] * self.mm]);
        (self.ox + x * self.k, self.oy + y * self.k)
    }
}

struct Canvas {
    s: String,
    labels: Vec<(f64, f64, f64, f64)>,
}

impl Canvas {
    fn line(&mut self, a: (f64, f64), b: (f64, f64), color: &str, width: f64) {
        let _ = writeln!(
            self.s,
            r#"<line x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="{color}" stroke-width="{width}" stroke-linecap="round"/>"#,
            a.0, a.1, b.0, b.1
        );
    }
    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, x: f64, y: f64, size: f64, anchor: &str, fill: &str, weight: &str, t: &str) {
        let _ = writeln!(
            self.s,
            r#"<text x="{x:.1}" y="{y:.1}" font-family="{FONT}" font-size="{size}" text-anchor="{anchor}" fill="{fill}" font-weight="{weight}">{}</text>"#,
            esc(t)
        );
    }
    /// Place a label if its box is free; returns whether it was placed.
    fn label(&mut self, x: f64, y: f64, size: f64, fill: &str, t: &str) -> bool {
        let w = t.chars().count() as f64 * size * 0.58 + 4.0;
        let h = size + 4.0;
        let rect = (x - w / 2.0, y - h + 3.0, x + w / 2.0, y + 3.0);
        if rect.0 < DRAW_X0 || rect.2 > DRAW_X1 {
            return false;
        }
        if self
            .labels
            .iter()
            .any(|r| !(rect.2 < r.0 || rect.0 > r.2 || rect.3 < r.1 || rect.1 > r.3))
        {
            return false;
        }
        self.labels.push(rect);
        let _ = writeln!(
            self.s,
            r##"<rect x="{:.1}" y="{:.1}" width="{w:.1}" height="{h:.1}" fill="#ffffff" fill-opacity="0.85"/>"##,
            rect.0, rect.1
        );
        self.text(x, y, size, "middle", fill, "normal", t);
        true
    }
}

fn unit(a: (f64, f64), b: (f64, f64)) -> Option<(f64, f64)> {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let l = (dx * dx + dy * dy).sqrt();
    (l > 1e-6).then(|| (dx / l, dy / l))
}

fn along(p: (f64, f64), d: (f64, f64), t: f64) -> (f64, f64) {
    (p.0 + d.0 * t, p.1 + d.1 * t)
}

/// Projected axis of a component at its first end point (from itself or a neighbour).
fn screen_axis(pcf: &Pcf, v: &View, c: &Component) -> Option<(f64, f64)> {
    if c.end_points.len() >= 2
        && let Some(d) = unit(v.pt(c.end_points[0].pos), v.pt(c.end_points[1].pos))
    {
        return Some(d);
    }
    let at = c
        .end_points
        .first()
        .map(|e| e.pos)
        .or(c.co_ords.as_ref().map(|e| e.pos))?;
    let tol = 0.5 / pcf.units.coord_to_mm();
    pcf.components
        .iter()
        .filter(|o| o.record != c.record && o.end_points.len() >= 2)
        .filter(|o| {
            o.end_points
                .iter()
                .any(|e| crate::model::dist(e.pos, at) < tol)
        })
        .find_map(|o| unit(v.pt(o.end_points[0].pos), v.pt(o.end_points[1].pos)))
}

/// Projected drawing extent (millimetres in iso space) and page height. Before/after diff drawings share
/// the union so both use one scale and position.
#[derive(Clone, Copy, Debug)]
pub struct Extent {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    h: f64,
}

impl Extent {
    pub fn of(pcf: &Pcf) -> Extent {
        let mm = pcf.units.coord_to_mm();
        let mut pts: Vec<(f64, f64)> = pcf
            .components
            .iter()
            .flat_map(|c| c.coords())
            .map(|p| iso([p[0] * mm, p[1] * mm, p[2] * mm]))
            .collect();
        for (_, r) in pcf.end_records() {
            if let Some(p) = r.get("CO-ORDS").and_then(crate::model::parse_num_triple) {
                pts.push(iso([p[0] * mm, p[1] * mm, p[2] * mm]));
            }
        }
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for p in &pts {
            x0 = x0.min(p.0);
            y0 = y0.min(p.1);
            x1 = x1.max(p.0);
            y1 = y1.max(p.1);
        }
        if pts.is_empty() {
            (x0, y0, x1, y1) = (0.0, 0.0, 1.0, 1.0);
        }
        let rows = bom(pcf).len();
        let h = (60.0 + rows as f64 * ROW_H + 40.0 + 200.0).max(1100.0);
        Extent { x0, y0, x1, y1, h }
    }

    pub fn union(self, o: Extent) -> Extent {
        Extent {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
            h: self.h.max(o.h),
        }
    }
}

const ROW_H: f64 = 17.0;

pub fn draw(
    pcf: &Pcf,
    marks: &HashMap<usize, Mark>,
    title_suffix: &str,
    extent: Option<Extent>,
) -> String {
    let rows = bom(pcf);
    let mut pt_of: HashMap<usize, usize> = HashMap::new();
    for r in &rows {
        for rec in &r.records {
            pt_of.insert(*rec, r.pt);
        }
    }
    let row_h = ROW_H;
    let Extent { x0, y0, x1, y1, h } = extent.unwrap_or_else(|| Extent::of(pcf));
    let (draw_y0, draw_y1) = (80.0, h - 150.0);
    let mm = pcf.units.coord_to_mm();

    // Fit the projected run into the drawing area.
    let margin = 70.0;
    let k = ((DRAW_X1 - DRAW_X0 - 2.0 * margin) / (x1 - x0).max(1e-6))
        .min((draw_y1 - draw_y0 - 2.0 * margin) / (y1 - y0).max(1e-6));
    let k = if k.is_finite() && k > 0.0 { k } else { 1.0 };
    let ox = (DRAW_X0 + DRAW_X1) / 2.0 - (x0 + x1) / 2.0 * k;
    let oy = (draw_y0 + draw_y1) / 2.0 - (y0 + y1) / 2.0 * k;
    let v = View { k, ox, oy, mm };

    let mut cv = Canvas {
        s: String::new(),
        labels: Vec::new(),
    };
    let _ = writeln!(
        cv.s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{h}" viewBox="0 0 {W} {h}">"#
    );
    let _ = writeln!(
        cv.s,
        r##"<rect width="100%" height="100%" fill="#ffffff"/>"##
    );
    // Border and frames.
    let _ = writeln!(
        cv.s,
        r##"<rect x="10" y="10" width="{}" height="{}" fill="none" stroke="#111827" stroke-width="2"/>"##,
        W - 20.0,
        h - 20.0
    );
    let _ = writeln!(
        cv.s,
        r##"<line x1="{PANEL_X}" y1="10" x2="{PANEL_X}" y2="{}" stroke="#111827" stroke-width="1.5"/>"##,
        h - 10.0
    );
    draw_grid(&mut cv, &v, draw_y0, draw_y1);

    // Diff halos underneath.
    for c in &pcf.components {
        if let Some(m) = marks.get(&c.record) {
            halo(&mut cv, &v, c, m.color());
        }
    }
    // Run geometry.
    for c in &pcf.components {
        draw_component(&mut cv, pcf, &v, c);
    }
    // End connections and open ends (CONTINUATION-flagged components are covered by their END-CONNECTION).
    for (i, r) in pcf.end_records() {
        if pcf.classes[i] == crate::model::Class::Component {
            continue;
        }
        let Some(p) = r
            .get("CO-ORDS")
            .or(r.get("END-POINT"))
            .and_then(crate::model::parse_num_triple)
        else {
            continue;
        };
        let at = v.pt(p);
        let kw = r.keyword().to_ascii_uppercase();
        let real = |k: &str| {
            r.get(k)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("NULL"))
        };
        // END-POSITION-NULL (and value NULL) is a plain end of the drawing: marker only, no text.
        let position = |p: &str| match p.trim().to_ascii_uppercase().as_str() {
            "" | "NULL" => None,
            "OPEN" => Some("OPEN END".to_string()),
            other => Some(other.replace('-', " ")),
        };
        let text = match kw.as_str() {
            "END-CONNECTION-PIPELINE" => Some(format!(
                "CONT. ON {}",
                real("CONNECTION-REFERENCE")
                    .or(real("PIPELINE-REFERENCE"))
                    .unwrap_or("?")
            )),
            "END-CONNECTION-EQUIPMENT" => Some(format!(
                "CONN. TO {}",
                real("CONNECTION-REFERENCE").unwrap_or("EQUIPMENT")
            )),
            "END-CONNECTION-NULL" => None,
            "END-POSITION" => position(&r.head.value),
            k if k.starts_with("END-POSITION") => {
                position(k.trim_start_matches("END-POSITION").trim_start_matches('-'))
            }
            k if k.starts_with("END-CONNECTION") => position(
                k.trim_start_matches("END-CONNECTION")
                    .trim_start_matches('-'),
            ),
            _ => None,
        };
        let _ = writeln!(
            cv.s,
            r##"<circle cx="{:.1}" cy="{:.1}" r="4" fill="none" stroke="#2563eb" stroke-width="1.5"/>"##,
            at.0, at.1
        );
        let Some(text) = text.map(|t| trunc(&t, 40)) else {
            continue;
        };
        let w = text.chars().count() as f64 * 11.0 * 0.58 + 4.0;
        for (dx, dy) in [
            (0.0, -10.0),
            (0.0, 22.0),
            (-(w / 2.0 + 10.0), 4.0),
            (w / 2.0 + 10.0, 4.0),
        ] {
            if cv.label(at.0 + dx, at.1 + dy, 11.0, "#2563eb", &text) {
                break;
            }
        }
    }
    // Bore labels on pipes, then BOM balloons on fittings.
    for c in pcf
        .components
        .iter()
        .filter(|c| c.kind.starts_with("PIPE") && c.end_points.len() >= 2)
    {
        let (a, b) = (v.pt(c.end_points[0].pos), v.pt(c.end_points[1].pos));
        let Some(d) = unit(a, b) else { continue };
        let l = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        if l < 50.0 {
            continue;
        }
        let Some(bore) = c.main_bore() else { continue };
        let mid = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        let n = (-d.1, d.0);
        let t = pcf.bore_label(bore);
        let _ = cv.label(
            mid.0 + n.0 * 13.0,
            mid.1 + n.1 * 13.0 + 4.0,
            12.0,
            "#374151",
            &t,
        ) || cv.label(
            mid.0 - n.0 * 13.0,
            mid.1 - n.1 * 13.0 + 4.0,
            12.0,
            "#374151",
            &t,
        );
    }
    for c in &pcf.components {
        let g = group_of(&c.kind);
        if !matches!(
            g,
            "valve"
                | "instrument"
                | "reducer"
                | "tee"
                | "flange"
                | "filter"
                | "fitting"
                | "elbow"
                | "support"
        ) {
            continue;
        }
        let Some(pt) = pt_of.get(&c.record) else {
            continue;
        };
        let Some(at) = c.centroid().map(|p| v.pt(p)) else {
            continue;
        };
        for (dx, dy) in [(22.0, -22.0), (-22.0, -22.0), (22.0, 22.0), (-22.0, 22.0)] {
            let (bx, by) = (at.0 + dx, at.1 + dy);
            let rect = (bx - 9.0, by - 9.0, bx + 9.0, by + 9.0);
            if cv
                .labels
                .iter()
                .any(|r| !(rect.2 < r.0 || rect.0 > r.2 || rect.3 < r.1 || rect.1 > r.3))
                || rect.0 < DRAW_X0
                || rect.2 > DRAW_X1
            {
                continue;
            }
            cv.labels.push(rect);
            cv.line(
                along(at, unit(at, (bx, by)).unwrap_or((0.0, 0.0)), 4.0),
                along((bx, by), unit((bx, by), at).unwrap_or((0.0, 0.0)), 9.0),
                "#6b7280",
                0.8,
            );
            let _ = writeln!(
                cv.s,
                r##"<circle cx="{bx:.1}" cy="{by:.1}" r="9" fill="#ffffff" stroke="#374151" stroke-width="1"/>"##
            );
            cv.text(
                bx,
                by + 3.8,
                10.0,
                "middle",
                "#111827",
                "bold",
                &pt.to_string(),
            );
            break;
        }
    }

    north_arrow(&mut cv, DRAW_X1 - 70.0, draw_y0 + 20.0);
    title_block(&mut cv, pcf, h, title_suffix);
    bom_table(&mut cv, pcf, &rows, row_h);
    if !marks.is_empty() {
        legend(&mut cv, draw_y1 - 10.0);
    }
    cv.s.push_str("</svg>\n");
    cv.s
}

fn draw_grid(cv: &mut Canvas, _v: &View, y0: f64, y1: f64) {
    // Faint isometric guide lines (30° both ways) to make the projection readable.
    let t = 30f64.to_radians().tan();
    let mut s = String::from(r##"<g stroke="#eef2f7" stroke-width="1">"##);
    let span = DRAW_X1 - DRAW_X0;
    let mut c = y0 - span * t;
    while c < y1 + span * t {
        for sign in [1.0, -1.0] {
            let (xa, xb) = (DRAW_X0, DRAW_X1);
            let ya = if sign > 0.0 { c } else { c + span * t };
            let yb = if sign > 0.0 { c + span * t } else { c };
            let _ = write!(
                s,
                r#"<line x1="{xa}" y1="{ya:.1}" x2="{xb}" y2="{yb:.1}"/>"#
            );
        }
        c += 60.0;
    }
    s.push_str("</g>\n");
    let _ = writeln!(
        cv.s,
        r#"<clipPath id="draw"><rect x="{DRAW_X0}" y="{y0}" width="{}" height="{}"/></clipPath>"#,
        DRAW_X1 - DRAW_X0,
        y1 - y0
    );
    let _ = writeln!(cv.s, r#"<g clip-path="url(#draw)">{s}</g>"#);
}

fn halo(cv: &mut Canvas, v: &View, c: &Component, color: &str) {
    let mut segs: Vec<((f64, f64), (f64, f64))> = Vec::new();
    if c.end_points.len() >= 2 {
        if let Some(cp) = c.centre {
            segs.push((v.pt(c.end_points[0].pos), v.pt(cp)));
            segs.push((v.pt(cp), v.pt(c.end_points[1].pos)));
        } else {
            segs.push((v.pt(c.end_points[0].pos), v.pt(c.end_points[1].pos)));
        }
    }
    if let (Some(cp), Some(b)) = (c.centre, &c.branch1) {
        segs.push((v.pt(cp), v.pt(b.pos)));
    }
    for (a, b) in &segs {
        let _ = writeln!(
            cv.s,
            r#"<line x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="{color}" stroke-opacity="0.45" stroke-width="14" stroke-linecap="round"/>"#,
            a.0, a.1, b.0, b.1
        );
    }
    if let Some(p) = c.centroid() {
        let p = v.pt(p);
        let _ = writeln!(
            cv.s,
            r#"<circle cx="{:.1}" cy="{:.1}" r="13" fill="{color}" fill-opacity="0.35"/>"#,
            p.0, p.1
        );
    }
}

fn draw_component(cv: &mut Canvas, pcf: &Pcf, v: &View, c: &Component) {
    let ep: Vec<(f64, f64)> = c.end_points.iter().map(|e| v.pt(e.pos)).collect();
    let g = group_of(&c.kind);
    let axis = screen_axis(pcf, v, c);
    let mid = if ep.len() >= 2 {
        ((ep[0].0 + ep[1].0) / 2.0, (ep[0].1 + ep[1].1) / 2.0)
    } else {
        ep.first().copied().unwrap_or((0.0, 0.0))
    };
    let pipe_w = 2.4;
    match g {
        "pipe" if ep.len() >= 2 => cv.line(ep[0], ep[1], INK, pipe_w),
        "elbow" if ep.len() >= 2 => {
            if let Some(cp) = c.centre {
                let cpv = v.pt(cp);
                // Bend drawn as a quadratic curve through the tangent point; elbows get a tick at each end.
                let _ = writeln!(
                    cv.s,
                    r#"<path d="M{:.1},{:.1} Q{:.1},{:.1} {:.1},{:.1}" fill="none" stroke="{INK}" stroke-width="{pipe_w}"/>"#,
                    ep[0].0, ep[0].1, cpv.0, cpv.1, ep[1].0, ep[1].1
                );
            } else {
                cv.line(ep[0], ep[1], INK, pipe_w);
            }
        }
        "tee" => {
            if ep.len() >= 2 {
                cv.line(ep[0], ep[1], INK, pipe_w);
            }
            let cp = c.centre.map(|p| v.pt(p)).unwrap_or(mid);
            for b in [&c.branch1, &c.branch2].into_iter().flatten() {
                cv.line(cp, v.pt(b.pos), INK, pipe_w);
            }
            if c.kind == "OLET" {
                let _ = writeln!(
                    cv.s,
                    r#"<circle cx="{:.1}" cy="{:.1}" r="4" fill="{INK}"/>"#,
                    cp.0, cp.1
                );
            }
        }
        "reducer" if ep.len() >= 2 => {
            let Some(d) = axis else { return };
            let n = (-d.1, d.0);
            let (a, b) = (along(mid, d, -9.0), along(mid, d, 9.0));
            cv.line(ep[0], a, INK, pipe_w);
            cv.line(b, ep[1], INK, pipe_w);
            let ecc = c.kind.ends_with("ECCENTRIC");
            let (wa, wb) = (8.0, 4.0);
            let off_b = if ecc { wa - wb } else { 0.0 };
            let pts = [
                along(a, n, wa),
                along(b, n, wb + off_b),
                along(b, n, -wb + off_b),
                along(a, n, -wa),
            ];
            poly(cv, &pts, "#ffffff", INK);
        }
        "valve" | "instrument" | "filter" if ep.len() >= 2 => {
            let cp = c
                .centre
                .filter(|_| c.kind.ends_with("-ANGLE"))
                .map(|p| v.pt(p));
            if let Some(cp) = cp {
                for e in &ep {
                    if let Some(d) = unit(cp, *e) {
                        let n = (-d.1, d.0);
                        cv.line(along(cp, d, 12.0), *e, INK, pipe_w);
                        poly(
                            cv,
                            &[
                                cp,
                                along(along(cp, d, 12.0), n, 6.0),
                                along(along(cp, d, 12.0), n, -6.0),
                            ],
                            "#ffffff",
                            INK,
                        );
                    }
                }
                return;
            }
            let Some(d) = axis else { return };
            let n = (-d.1, d.0);
            let (a, b) = (along(mid, d, -11.0), along(mid, d, 11.0));
            cv.line(ep[0], a, INK, pipe_w);
            cv.line(b, ep[1], INK, pipe_w);
            match g {
                "valve" => {
                    poly(
                        cv,
                        &[
                            along(a, n, 7.0),
                            along(b, n, -7.0),
                            along(b, n, 7.0),
                            along(a, n, -7.0),
                        ],
                        "#ffffff",
                        INK,
                    );
                    // Stem and handwheel.
                    let top = (mid.0, mid.1 - 16.0);
                    cv.line(mid, top, INK, 1.2);
                    cv.line((top.0 - 7.0, top.1), (top.0 + 7.0, top.1), INK, 2.0);
                }
                "instrument" => {
                    cv.line(a, b, INK, pipe_w);
                    let _ = writeln!(
                        cv.s,
                        r#"<circle cx="{:.1}" cy="{:.1}" r="8" fill="white" stroke="{INK}" stroke-width="1.5"/>"#,
                        mid.0, mid.1
                    );
                }
                _ => {
                    poly(
                        cv,
                        &[
                            along(along(a, n, 7.0), d, 0.0),
                            along(b, n, 7.0),
                            along(b, n, -7.0),
                            along(a, n, -7.0),
                        ],
                        "#ffffff",
                        INK,
                    );
                    cv.line(along(a, n, 7.0), along(b, n, -7.0), INK, 1.0);
                }
            }
        }
        "flange" => {
            if ep.len() >= 2 {
                cv.line(ep[0], ep[1], INK, pipe_w);
            }
            let Some(d) = axis else { return };
            let n = (-d.1, d.0);
            let face = ep.first().copied().unwrap_or(mid);
            if c.kind == "FLANGE-BLIND" {
                let far = ep.get(1).copied().unwrap_or(face);
                cv.line(along(far, n, 8.0), along(far, n, -8.0), INK, 4.0);
            } else {
                // Flange face perpendicular to the run, plus a short hub line.
                cv.line(along(face, n, 8.0), along(face, n, -8.0), INK, 2.2);
                let hub = along(face, d, 4.0);
                cv.line(along(hub, n, 5.0), along(hub, n, -5.0), INK, 1.2);
            }
        }
        "gasket" => {
            let Some(d) = axis else { return };
            let n = (-d.1, d.0);
            cv.line(along(mid, n, 7.0), along(mid, n, -7.0), "#6b7280", 1.2);
        }
        "weld" if !ep.is_empty() => {
            let field = c
                .skey
                .as_deref()
                .is_some_and(|k| k.starts_with("WF") || k == "FW");
            let fill = if field { "#ffffff" } else { INK };
            let _ = writeln!(
                cv.s,
                r#"<circle cx="{:.1}" cy="{:.1}" r="3" fill="{fill}" stroke="{INK}" stroke-width="1.2"/>"#,
                ep[0].0, ep[0].1
            );
        }
        "support" => {
            let Some(p) = c
                .co_ords
                .as_ref()
                .map(|e| v.pt(e.pos))
                .or(ep.first().copied())
            else {
                return;
            };
            poly(
                cv,
                &[p, (p.0 - 7.0, p.1 + 11.0), (p.0 + 7.0, p.1 + 11.0)],
                "#fb923c",
                "#9a3412",
            );
            cv.line(
                (p.0 - 10.0, p.1 + 13.0),
                (p.0 + 10.0, p.1 + 13.0),
                "#9a3412",
                1.5,
            );
            let label = c.skey.clone().unwrap_or_else(|| "SUPP".into());
            let _ = cv.label(p.0, p.1 + 27.0, 10.0, "#9a3412", &label);
        }
        "bolt" => {}
        _ => {
            if ep.len() >= 2 {
                cv.line(ep[0], ep[1], INK, pipe_w);
                if let Some(d) = axis {
                    let n = (-d.1, d.0);
                    let (a, b) = (along(mid, d, -6.0), along(mid, d, 6.0));
                    poly(
                        cv,
                        &[
                            along(a, n, 6.0),
                            along(b, n, 6.0),
                            along(b, n, -6.0),
                            along(a, n, -6.0),
                        ],
                        "#ffffff",
                        INK,
                    );
                }
            } else if let Some(p) = ep
                .first()
                .copied()
                .or_else(|| c.co_ords.as_ref().map(|e| v.pt(e.pos)))
            {
                let _ = writeln!(
                    cv.s,
                    r#"<rect x="{:.1}" y="{:.1}" width="10" height="10" fill="white" stroke="{INK}"/>"#,
                    p.0 - 5.0,
                    p.1 - 5.0
                );
            }
            if let (Some(cp), Some(b)) = (c.centre, &c.branch1) {
                cv.line(v.pt(cp), v.pt(b.pos), INK, pipe_w);
            }
        }
    }
}

fn poly(cv: &mut Canvas, pts: &[(f64, f64)], fill: &str, stroke: &str) {
    let d: Vec<String> = pts
        .iter()
        .map(|p| format!("{:.1},{:.1}", p.0, p.1))
        .collect();
    let _ = writeln!(
        cv.s,
        r#"<polygon points="{}" fill="{fill}" stroke="{stroke}" stroke-width="1.5" stroke-linejoin="round"/>"#,
        d.join(" ")
    );
}

fn north_arrow(cv: &mut Canvas, x: f64, y: f64) {
    // North points up-right at 30° in a piping iso.
    let (c, s) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
    let tip = (x + 34.0 * c, y + 20.0 - 34.0 * s);
    let base = (x, y + 20.0);
    cv.line(base, tip, INK, 2.0);
    poly(
        cv,
        &[
            tip,
            (tip.0 - 10.0 * c + 4.0 * s, tip.1 + 10.0 * s + 4.0 * c),
            (tip.0 - 10.0 * c - 4.0 * s, tip.1 + 10.0 * s - 4.0 * c),
        ],
        INK,
        INK,
    );
    cv.text(tip.0 + 8.0, tip.1 - 2.0, 14.0, "start", INK, "bold", "N");
}

fn title_block(cv: &mut Canvas, pcf: &Pcf, h: f64, suffix: &str) {
    let refs: Vec<&str> = pcf.pipelines.iter().map(|p| p.reference.as_str()).collect();
    let line = if refs.is_empty() {
        "PIPELINE".to_string()
    } else {
        refs.join(", ")
    };
    cv.text(
        DRAW_X0 + 10.0,
        50.0,
        24.0,
        "start",
        INK,
        "bold",
        &trunc(&format!("{line}{suffix}"), 70),
    );
    let y = h - 130.0;
    let _ = writeln!(
        cv.s,
        r##"<line x1="10" y1="{y}" x2="{PANEL_X}" y2="{y}" stroke="#111827" stroke-width="1.5"/>"##
    );
    let pl = pcf.pipelines.first().map(|p| &pcf.doc.records[p.record]);
    let attr = |k: &str| {
        pl.and_then(|r| r.get(k))
            .filter(|s| !s.is_empty())
            .unwrap_or("-")
            .to_string()
    };
    let pipe_len: f64 = pcf
        .components
        .iter()
        .filter(|c| c.kind.starts_with("PIPE"))
        .map(|c| c.length())
        .sum::<f64>()
        * pcf.units.coord_to_mm()
        / 1000.0;
    let fields = [
        ("PIPING SPEC", attr("PIPING-SPEC")),
        ("INSULATION", attr("INSULATION-SPEC")),
        ("TRACING", attr("TRACING-SPEC")),
        ("REVISION", attr("REVISION")),
        (
            "DATE",
            pl.and_then(|r| r.get("DATE-DMY").or(r.get("Date-DMY")))
                .unwrap_or("-")
                .to_string(),
        ),
        (
            "UNITS",
            format!("bore {} / co-ords {}", pcf.units.bore, pcf.units.coords),
        ),
        ("COMPONENTS", pcf.components.len().to_string()),
        ("PIPE LENGTH", format!("{pipe_len:.2} m")),
    ];
    for (i, (k, val)) in fields.iter().enumerate() {
        let col = (i % 4) as f64;
        let row = (i / 4) as f64;
        let x = 25.0 + col * 265.0;
        let yy = y + 30.0 + row * 46.0;
        cv.text(x, yy, 10.0, "start", "#6b7280", "normal", k);
        cv.text(x, yy + 18.0, 14.0, "start", INK, "bold", &trunc(val, 30));
    }
    cv.text(
        DRAW_X1,
        h - 22.0,
        10.0,
        "end",
        "#9ca3af",
        "normal",
        "Schematic isometric — not to scale for fabrication. Generated from PCF by theuth.",
    );
}

fn bom_table(cv: &mut Canvas, pcf: &Pcf, rows: &[BomRow], row_h: f64) {
    let x = PANEL_X + 12.0;
    cv.text(x, 45.0, 18.0, "start", INK, "bold", "BILL OF MATERIALS");
    let cols = [
        (x, "PT"),
        (x + 26.0, "QTY"),
        (x + 84.0, "SIZE"),
        (x + 158.0, "ITEM CODE"),
        (x + 262.0, "DESCRIPTION"),
    ];
    let hy = 72.0;
    let _ = writeln!(
        cv.s,
        r##"<rect x="{}" y="{}" width="{}" height="{row_h}" fill="#f3f4f6"/>"##,
        PANEL_X + 4.0,
        hy - 12.5,
        W - 10.0 - PANEL_X - 8.0
    );
    for (cx, t) in cols {
        cv.text(cx, hy, 10.5, "start", "#374151", "bold", t);
    }
    for (i, r) in rows.iter().enumerate() {
        let y = hy + row_h * (i as f64 + 1.0);
        if i % 2 == 1 {
            let _ = writeln!(
                cv.s,
                r##"<rect x="{}" y="{}" width="{}" height="{row_h}" fill="#f9fafb"/>"##,
                PANEL_X + 4.0,
                y - 12.5,
                W - 10.0 - PANEL_X - 8.0
            );
        }
        let desc = if r.description.is_empty() {
            r.kind.clone()
        } else {
            r.description.clone()
        };
        let vals = [
            r.pt.to_string(),
            r.qty(pcf),
            trunc(&r.size, 12),
            trunc(&r.item_code, 17),
            trunc(&desc, 37),
        ];
        for ((cx, _), t) in cols.iter().zip(vals.iter()) {
            cv.text(*cx, y, 10.0, "start", INK, "normal", t);
        }
    }
    let welds = pcf.components.iter().filter(|c| c.kind == "WELD").count();
    let supports = pcf
        .components
        .iter()
        .filter(|c| c.kind == "SUPPORT")
        .count();
    let y = hy + row_h * (rows.len() as f64 + 2.0);
    cv.text(
        x,
        y,
        11.0,
        "start",
        "#374151",
        "normal",
        &format!("Welds: {welds}    Supports: {supports}"),
    );
}

fn legend(cv: &mut Canvas, y: f64) {
    let mut x = DRAW_X0 + 10.0;
    for (m, t) in [
        (Mark::Added, "added"),
        (Mark::Removed, "removed"),
        (Mark::Changed, "changed"),
    ] {
        let _ = writeln!(
            cv.s,
            r#"<rect x="{x}" y="{}" width="14" height="14" fill="{}" fill-opacity="0.5"/>"#,
            y - 11.0,
            m.color()
        );
        cv.text(x + 20.0, y, 12.0, "start", INK, "normal", t);
        x += 90.0;
    }
}
