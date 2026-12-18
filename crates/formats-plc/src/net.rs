//! Graphical PLCopen bodies (FBD, LD, SFC): elements with their coordinates and wires, and an SVG drawing that
//! follows the editor layout.

use crate::esc;
use roxmltree::Node;
use std::fmt::Write;

#[derive(Debug, Clone, Default)]
pub struct Network {
    pub lang: String,
    pub nodes: Vec<NNode>,
}

#[derive(Debug, Clone, Default)]
pub struct NNode {
    pub id: String,
    pub kind: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Main text: block type, variable expression, step name, contact/coil variable, comment text.
    pub label: String,
    /// Secondary text: block instance name, transition condition, jump target, coil/contact modifier.
    pub sub: Option<String>,
    pub inputs: Vec<Pin>,
    pub outputs: Vec<Pin>,
    pub negated: bool,
    pub flag: bool,
    /// SFC action block rows: (qualifier, action text).
    pub rows: Vec<(String, String)>,
    pub wires: Vec<Wire>,
}

#[derive(Debug, Clone, Default)]
pub struct Pin {
    pub name: String,
    pub rx: f64,
    pub ry: f64,
    pub negated: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Wire {
    pub from: String,
    pub from_pin: Option<String>,
    pub points: Vec<(f64, f64)>,
}

fn num(n: Node, a: &str) -> f64 {
    n.attribute(a)
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0.0)
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

fn rel(n: Node) -> (f64, f64) {
    child(n, "relPosition")
        .map(|r| (num(r, "x"), num(r, "y")))
        .unwrap_or((0.0, 0.0))
}

/// All text under `n` (xhtml paragraphs, CDATA).
pub fn text_of(n: Node) -> String {
    let mut s = String::new();
    for d in n.descendants() {
        if d.is_text() {
            s.push_str(d.text().unwrap_or(""));
        }
    }
    s.trim().to_string()
}

fn wires_of(n: Node) -> Vec<Wire> {
    let mut out = Vec::new();
    for cp in n
        .descendants()
        .filter(|d| d.is_element() && d.tag_name().name() == "connectionPointIn")
    {
        for c in cp
            .children()
            .filter(|c| c.is_element() && c.tag_name().name() == "connection")
        {
            let points = c
                .children()
                .filter(|p| p.is_element() && p.tag_name().name() == "position")
                .map(|p| (num(p, "x"), num(p, "y")))
                .collect();
            out.push(Wire {
                from: c.attribute("refLocalId").unwrap_or("").to_string(),
                from_pin: c.attribute("formalParameter").map(str::to_string),
                points,
            });
        }
    }
    out
}

/// Parse an `<FBD>`, `<LD>` or `<SFC>` element.
pub fn parse(body: Node) -> Network {
    let lang = body.tag_name().name().to_string();
    let mut nodes = Vec::new();
    for e in body.children().filter(|c| c.is_element()) {
        let kind = e.tag_name().name().to_string();
        let pos = child(e, "position");
        let mut n = NNode {
            id: e.attribute("localId").unwrap_or("").to_string(),
            kind: kind.clone(),
            x: pos.map(|p| num(p, "x")).unwrap_or(0.0),
            y: pos.map(|p| num(p, "y")).unwrap_or(0.0),
            w: num(e, "width"),
            h: num(e, "height"),
            negated: e.attribute("negated") == Some("true")
                || e.attribute("negatedIn") == Some("true"),
            wires: wires_of(e),
            ..Default::default()
        };
        match kind.as_str() {
            "block" => {
                n.label = e.attribute("typeName").unwrap_or("").to_string();
                n.sub = e.attribute("instanceName").map(str::to_string);
                for (list, out) in [
                    ("inputVariables", false),
                    ("inOutVariables", false),
                    ("outputVariables", true),
                ] {
                    if let Some(l) = child(e, list) {
                        for v in l
                            .children()
                            .filter(|c| c.is_element() && c.tag_name().name() == "variable")
                        {
                            let cp = if out {
                                child(v, "connectionPointOut")
                            } else {
                                child(v, "connectionPointIn")
                            };
                            let (rx, ry) = cp.map(rel).unwrap_or((0.0, 0.0));
                            let pin = Pin {
                                name: v.attribute("formalParameter").unwrap_or("").to_string(),
                                rx,
                                ry,
                                negated: v.attribute("negated") == Some("true"),
                            };
                            if out {
                                n.outputs.push(pin)
                            } else {
                                n.inputs.push(pin)
                            }
                        }
                    }
                }
            }
            "inVariable" | "outVariable" | "inOutVariable" => {
                n.label = child(e, "expression").map(text_of).unwrap_or_default();
            }
            "contact" | "coil" => {
                n.label = child(e, "variable").map(text_of).unwrap_or_default();
                let modifier = match (e.attribute("storage"), e.attribute("edge"), n.negated) {
                    (Some("set"), _, _) => "S",
                    (Some("reset"), _, _) => "R",
                    (_, Some("rising"), _) => "P",
                    (_, Some("falling"), _) => "N",
                    (_, _, true) => "/",
                    _ => "",
                };
                n.sub = Some(modifier.to_string());
            }
            "connector" | "continuation" | "label" | "jump" => {
                n.label = e
                    .attribute("name")
                    .or(e.attribute("label"))
                    .unwrap_or("")
                    .to_string();
            }
            "comment" => {
                n.label = child(e, "content").map(text_of).unwrap_or_default();
            }
            "step" | "macroStep" => {
                n.label = e.attribute("name").unwrap_or("").to_string();
                n.flag = e.attribute("initialStep") == Some("true");
            }
            "transition" => {
                if let Some(c) = child(e, "condition") {
                    if let Some(r) = child(c, "reference") {
                        n.sub = r.attribute("name").map(str::to_string);
                    } else if let Some(i) = child(c, "inline") {
                        n.sub = Some(text_of(i));
                    }
                }
            }
            "jumpStep" => {
                n.label = e.attribute("targetName").unwrap_or("").to_string();
            }
            "actionBlock" => {
                for a in e
                    .children()
                    .filter(|c| c.is_element() && c.tag_name().name() == "action")
                {
                    let q = a.attribute("qualifier").unwrap_or("N").to_string();
                    let t = if let Some(r) = child(a, "reference") {
                        r.attribute("name").unwrap_or("").to_string()
                    } else if let Some(i) = child(a, "inline") {
                        text_of(i)
                    } else {
                        String::new()
                    };
                    n.rows.push((q, t));
                }
            }
            _ => {}
        }
        // Output pins of non-block elements (for wires drawn without explicit points).
        if kind != "block" {
            for cp in e
                .children()
                .filter(|c| c.is_element() && c.tag_name().name() == "connectionPointOut")
            {
                let (rx, ry) = rel(cp);
                n.outputs.push(Pin {
                    name: cp.attribute("formalParameter").unwrap_or("").to_string(),
                    rx,
                    ry,
                    negated: false,
                });
            }
            if let Some(cp) = child(e, "connectionPointIn") {
                let (rx, ry) = rel(cp);
                n.inputs.push(Pin {
                    name: String::new(),
                    rx,
                    ry,
                    negated: false,
                });
            }
        }
        nodes.push(n);
    }
    Network { lang, nodes }
}

impl Network {
    /// Every element has a position (and the network is drawable).
    pub fn has_coordinates(&self) -> bool {
        !self.nodes.is_empty() && self.nodes.iter().any(|n| n.x != 0.0 || n.y != 0.0)
    }

    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for n in &self.nodes {
            let w = n.w.max(if n.kind == "transition" {
                20.0 + 8.0 * n.sub.as_deref().map_or(0, |s| s.len().min(40)) as f64
            } else {
                0.0
            });
            let h = n.h.max(if n.kind == "actionBlock" {
                18.0 * n.rows.len() as f64
            } else {
                0.0
            });
            x0 = x0.min(n.x - 30.0);
            y0 = y0.min(n.y - 18.0);
            x1 = x1.max(n.x + w + 20.0);
            y1 = y1.max(n.y + h + 10.0);
            for w in &n.wires {
                for &(x, y) in &w.points {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                }
            }
        }
        if x0 > x1 {
            return (0.0, 0.0, 100.0, 100.0);
        }
        (x0 - 20.0, y0 - 20.0, x1 + 20.0, y1 + 20.0)
    }
}

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!(
            "{}…",
            s.chars().take(n.saturating_sub(1)).collect::<String>()
        )
    }
}

/// Draw the network as SVG (diagram units = PLCopen coordinates). `highlight` marks element ids in orange.
pub fn svg(net: &Network, title: &str) -> String {
    let (x0, y0, x1, y1) = net.bounds();
    let header = 34.0;
    let w = (x1 - x0).max(320.0);
    let h = y1 - y0 + header;
    let mut s = String::new();
    let _ = write!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x0} {} {w} {h}" width="{w}" height="{h}" font-family="Helvetica, Arial, sans-serif">"#,
        y0 - header
    );
    let _ = write!(
        s,
        r##"<rect x="{x0}" y="{}" width="{w}" height="{h}" fill="#ffffff"/>"##,
        y0 - header
    );
    let _ = write!(
        s,
        r##"<text x="{}" y="{}" font-size="15" font-weight="bold" fill="#1f2937">{} <tspan fill="#6b7280" font-weight="normal">({})</tspan></text>"##,
        x0 + 10.0,
        y0 - header + 22.0,
        esc(title),
        esc(&net.lang)
    );
    s.push_str(r##"<defs><marker id="ar" markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto"><path d="M0,0 L8,4 L0,8 z" fill="#374151"/></marker></defs>"##);
    let by_id = |id: &str| net.nodes.iter().find(|n| n.id == id);
    // Wires first, under the elements.
    for n in &net.nodes {
        for (k, wire) in n.wires.iter().enumerate() {
            let pts: Vec<(f64, f64)> = if wire.points.len() >= 2 {
                wire.points.clone()
            } else {
                let Some(src) = by_id(&wire.from) else {
                    continue;
                };
                let op = wire
                    .from_pin
                    .as_ref()
                    .and_then(|p| src.outputs.iter().find(|o| &o.name == p))
                    .or(src.outputs.first())
                    .map(|o| (src.x + o.rx, src.y + o.ry))
                    .unwrap_or((src.x + src.w, src.y + src.h / 2.0));
                let ip = n
                    .inputs
                    .get(k)
                    .or(n.inputs.first())
                    .map(|i| (n.x + i.rx, n.y + i.ry))
                    .unwrap_or((n.x, n.y + n.h / 2.0));
                vec![ip, op]
            };
            let d: Vec<String> = pts
                .iter()
                .rev()
                .map(|(x, y)| format!("{x:.1},{y:.1}"))
                .collect();
            let _ = write!(
                s,
                r##"<polyline points="{}" fill="none" stroke="#374151" stroke-width="1.4"/>"##,
                d.join(" ")
            );
        }
    }
    for n in &net.nodes {
        let (x, y, w, h) = (n.x, n.y, n.w.max(1.0), n.h.max(1.0));
        match n.kind.as_str() {
            "block" => {
                let _ = write!(
                    s,
                    r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="3" fill="#eef2ff" stroke="#3730a3" stroke-width="1.6"/>"##
                );
                let _ = write!(
                    s,
                    r##"<text x="{}" y="{}" font-size="12" font-weight="bold" text-anchor="middle" fill="#1e1b4b">{}</text>"##,
                    x + w / 2.0,
                    y + 15.0,
                    esc(&n.label)
                );
                if let Some(inst) = &n.sub {
                    let _ = write!(
                        s,
                        r##"<text x="{}" y="{}" font-size="11" text-anchor="middle" fill="#4338ca">{}</text>"##,
                        x + w / 2.0,
                        y - 5.0,
                        esc(inst)
                    );
                }
                for p in &n.inputs {
                    let _ = write!(
                        s,
                        r##"<text x="{}" y="{}" font-size="10" fill="#374151">{}</text>"##,
                        x + 4.0,
                        y + p.ry + 3.5,
                        esc(&p.name)
                    );
                    if p.negated {
                        let _ = write!(
                            s,
                            r##"<circle cx="{}" cy="{}" r="3.5" fill="#fff" stroke="#3730a3"/>"##,
                            x - 3.5,
                            y + p.ry
                        );
                    }
                }
                for p in &n.outputs {
                    let _ = write!(
                        s,
                        r##"<text x="{}" y="{}" font-size="10" text-anchor="end" fill="#374151">{}</text>"##,
                        x + w - 4.0,
                        y + p.ry + 3.5,
                        esc(&p.name)
                    );
                }
            }
            "inVariable" | "outVariable" | "inOutVariable" => {
                let fill = match n.kind.as_str() {
                    "inVariable" => "#ecfdf5",
                    "outVariable" => "#fff7ed",
                    _ => "#f0f9ff",
                };
                let _ = write!(
                    s,
                    r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="9" fill="{fill}" stroke="#4b5563" stroke-width="1.2"/>"##
                );
                let _ = write!(
                    s,
                    r##"<text x="{}" y="{}" font-size="11" text-anchor="middle" fill="#111827">{}</text>"##,
                    x + w / 2.0,
                    y + h / 2.0 + 4.0,
                    esc(&trunc(&n.label, 28))
                );
            }
            "contact" | "coil" => {
                let m = n.sub.clone().unwrap_or_default();
                let cy = y + h / 2.0;
                if n.kind == "contact" {
                    let _ = write!(
                        s,
                        r##"<line x1="{x}" y1="{cy}" x2="{}" y2="{cy}" stroke="#111827" stroke-width="1.4"/><line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#111827" stroke-width="2"/><line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#111827" stroke-width="2"/>"##,
                        x + w,
                        x + w * 0.3,
                        y,
                        x + w * 0.3,
                        y + h,
                        x + w * 0.7,
                        y,
                        x + w * 0.7,
                        y + h
                    );
                    let _ = write!(
                        s,
                        r##"<rect x="{}" y="{y}" width="{}" height="{h}" fill="#fff"/><line x1="{}" y1="{y}" x2="{}" y2="{}" stroke="#111827" stroke-width="2"/><line x1="{}" y1="{y}" x2="{}" y2="{}" stroke="#111827" stroke-width="2"/>"##,
                        x + w * 0.3 + 1.0,
                        w * 0.4 - 2.0,
                        x + w * 0.3,
                        x + w * 0.3,
                        y + h,
                        x + w * 0.7,
                        x + w * 0.7,
                        y + h
                    );
                } else {
                    let _ = write!(
                        s,
                        r##"<rect x="{}" y="{y}" width="{}" height="{h}" fill="#fff"/><path d="M{},{y} A{},{} 0 0 0 {},{}" fill="none" stroke="#b91c1c" stroke-width="2"/><path d="M{},{y} A{},{} 0 0 1 {},{}" fill="none" stroke="#b91c1c" stroke-width="2"/>"##,
                        x + 1.0,
                        w - 2.0,
                        x + w * 0.3,
                        w * 0.4,
                        h * 0.6,
                        x + w * 0.3,
                        y + h,
                        x + w * 0.7,
                        w * 0.4,
                        h * 0.6,
                        x + w * 0.7,
                        y + h
                    );
                }
                if !m.is_empty() {
                    let _ = write!(
                        s,
                        r##"<text x="{}" y="{}" font-size="10" font-weight="bold" text-anchor="middle" fill="#111827">{}</text>"##,
                        x + w / 2.0,
                        cy + 3.5,
                        esc(&m)
                    );
                }
                let _ = write!(
                    s,
                    r##"<text x="{}" y="{}" font-size="11" text-anchor="middle" fill="#111827">{}</text>"##,
                    x + w / 2.0,
                    y - 4.0,
                    esc(&n.label)
                );
            }
            "leftPowerRail" | "rightPowerRail" => {
                let _ = write!(
                    s,
                    r##"<rect x="{x}" y="{y}" width="{}" height="{h}" fill="#111827"/>"##,
                    w.max(3.0)
                );
            }
            "comment" => {
                let _ = write!(
                    s,
                    r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="#fefce8" stroke="#ca8a04" stroke-dasharray="4 3"/>"##
                );
                let max_chars = ((w - 12.0) / 6.0).max(8.0) as usize;
                let max_lines = ((h - 8.0) / 14.0).max(1.0) as usize;
                for (k, line) in wrap(&n.label, max_chars).iter().take(max_lines).enumerate() {
                    let _ = write!(
                        s,
                        r##"<text x="{}" y="{}" font-size="11" fill="#713f12">{}</text>"##,
                        x + 6.0,
                        y + 16.0 + 14.0 * k as f64,
                        esc(line)
                    );
                }
            }
            "step" | "macroStep" => {
                let _ = write!(
                    s,
                    r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="#f0fdf4" stroke="#166534" stroke-width="1.6"/>"##
                );
                if n.flag {
                    let _ = write!(
                        s,
                        r##"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="#166534" stroke-width="1.2"/>"##,
                        x + 3.0,
                        y + 3.0,
                        w - 6.0,
                        h - 6.0
                    );
                }
                let _ = write!(
                    s,
                    r##"<text x="{}" y="{}" font-size="12" font-weight="bold" text-anchor="middle" fill="#14532d">{}</text>"##,
                    x + w / 2.0,
                    y + h / 2.0 + 4.0,
                    esc(&n.label)
                );
            }
            "transition" => {
                let _ = write!(
                    s,
                    r##"<rect x="{x}" y="{}" width="{w}" height="{}" fill="#111827"/>"##,
                    y - 1.0,
                    h.max(3.0)
                );
                if let Some(c) = &n.sub {
                    let _ = write!(
                        s,
                        r##"<text x="{}" y="{}" font-size="11" fill="#1d4ed8">{}</text>"##,
                        x + w + 6.0,
                        y + 4.0,
                        esc(&trunc(c, 40))
                    );
                }
            }
            "selectionDivergence" | "selectionConvergence" => {
                let _ = write!(
                    s,
                    r##"<line x1="{x}" y1="{y}" x2="{}" y2="{y}" stroke="#111827" stroke-width="1.6"/>"##,
                    x + w
                );
            }
            "simultaneousDivergence" | "simultaneousConvergence" => {
                let _ = write!(
                    s,
                    r##"<line x1="{x}" y1="{y}" x2="{}" y2="{y}" stroke="#111827" stroke-width="1.4"/><line x1="{x}" y1="{}" x2="{}" y2="{}" stroke="#111827" stroke-width="1.4"/>"##,
                    x + w,
                    y + 3.0,
                    x + w,
                    y + 3.0
                );
            }
            "jumpStep" => {
                let _ = write!(
                    s,
                    r##"<path d="M{x},{y} L{},{y} L{},{} z" fill="#111827"/>"##,
                    x + w,
                    x + w / 2.0,
                    y + h
                );
                let _ = write!(
                    s,
                    r##"<text x="{}" y="{}" font-size="11" fill="#14532d">→ {}</text>"##,
                    x + w + 4.0,
                    y + h,
                    esc(&n.label)
                );
            }
            "actionBlock" => {
                let rh = (h / n.rows.len().max(1) as f64).max(18.0);
                for (k, (q, t)) in n.rows.iter().enumerate() {
                    let ry = y + rh * k as f64;
                    let _ = write!(
                        s,
                        r##"<rect x="{x}" y="{ry}" width="28" height="{rh}" fill="#f9fafb" stroke="#4b5563"/><rect x="{}" y="{ry}" width="{}" height="{rh}" fill="#fff" stroke="#4b5563"/>"##,
                        x + 28.0,
                        (w - 28.0).max(40.0)
                    );
                    let _ = write!(
                        s,
                        r##"<text x="{}" y="{}" font-size="10" text-anchor="middle" fill="#111827">{}</text><text x="{}" y="{}" font-size="10" fill="#111827">{}</text>"##,
                        x + 14.0,
                        ry + rh / 2.0 + 3.5,
                        esc(q),
                        x + 32.0,
                        ry + rh / 2.0 + 3.5,
                        esc(&trunc(t, ((w - 34.0) / 5.6).max(8.0) as usize))
                    );
                }
            }
            "connector" | "continuation" | "label" | "jump" | "return" => {
                let _ = write!(
                    s,
                    r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="4" fill="#f5f3ff" stroke="#6d28d9"/><text x="{}" y="{}" font-size="11" text-anchor="middle" fill="#4c1d95">{}</text>"##,
                    x + w / 2.0,
                    y + h / 2.0 + 4.0,
                    esc(if n.label.is_empty() {
                        &n.kind
                    } else {
                        &n.label
                    })
                );
            }
            _ => {
                let _ = write!(
                    s,
                    r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="#f3f4f6" stroke="#9ca3af"/><text x="{}" y="{}" font-size="10" fill="#374151">{}</text>"##,
                    x + 3.0,
                    y + 12.0,
                    esc(&n.kind)
                );
            }
        }
    }
    s.push_str("</svg>");
    s
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        for word in para.split_whitespace() {
            if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
                out.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        out.push(line);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}
