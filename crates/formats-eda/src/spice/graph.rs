//! Schematic-free connectivity graph: elements and nets as a bipartite graph, laid out by a deterministic
//! force-directed pass, drawn as SVG. Ground and heavily shared rails become per-pin tags instead of hubs.

use super::parse::{Netlist, canon, kind_name, nets};
use crate::{esc, f};
use formats::{Ctx, FmtError};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

pub(crate) struct GraphOpts {
    pub scope: Option<String>,
    pub max_elements: usize,
    /// Extra nets drawn as tags (canonical names).
    pub rails: Vec<String>,
}

pub(crate) struct GraphStats {
    pub elements: usize,
    pub nets: usize,
    pub rails: Vec<String>,
}

fn kind_color(k: char) -> &'static str {
    match k {
        'R' => "#d9822b",
        'C' => "#2b8cd9",
        'L' => "#8a5cd9",
        'D' => "#d94a4a",
        'Q' | 'M' | 'J' | 'Z' => "#2fa36b",
        'V' | 'I' => "#c9a227",
        'E' | 'F' | 'G' | 'H' | 'B' => "#b0559e",
        'X' => "#4a5a78",
        _ => "#6f7782",
    }
}

/// Lay out and draw the graph for one scope.
pub(crate) fn render_svg(
    nl: &Netlist,
    opts: &GraphOpts,
    ctx: &Ctx,
) -> Result<(String, GraphStats), FmtError> {
    let all_nets = nets(nl);
    let els: Vec<usize> = (0..nl.elements.len())
        .filter(|&i| nl.elements[i].scope == opts.scope)
        .collect();
    if els.is_empty() {
        return Err(FmtError::Args(match &opts.scope {
            Some(s) => format!("subcircuit {s:?} has no elements"),
            None => "the top level has no elements; pass `subckt` to draw a subcircuit".into(),
        }));
    }
    if els.len() > opts.max_elements {
        return Err(FmtError::TooLarge(format!(
            "{} elements in this scope (max_elements = {}); pass `subckt` or raise `max_elements`",
            els.len(),
            opts.max_elements
        )));
    }
    let el_set: HashSet<usize> = els.iter().copied().collect();
    // Nets touching these elements.
    let mut scope_nets: Vec<usize> = Vec::new();
    for (ni, n) in all_nets.iter().enumerate() {
        if n.pins.iter().any(|(e, _)| el_set.contains(e)) {
            scope_nets.push(ni);
        }
    }
    let rail_threshold = 8usize.max(els.len() / 6);
    let mut rails: HashSet<usize> = HashSet::new();
    for &ni in &scope_nets {
        let n = &all_nets[ni];
        let c = canon(&n.name);
        let pins = n.pins.iter().filter(|(e, _)| el_set.contains(e)).count();
        if c == "0" || opts.rails.iter().any(|r| canon(r) == c) || pins > rail_threshold {
            rails.insert(ni);
        }
    }
    // Graph nodes: elements then non-rail nets.
    let mut gid: HashMap<(bool, usize), usize> = HashMap::new();
    let mut labels: Vec<(bool, usize)> = Vec::new();
    for &e in &els {
        gid.insert((true, e), labels.len());
        labels.push((true, e));
    }
    for &ni in &scope_nets {
        if !rails.contains(&ni) {
            gid.insert((false, ni), labels.len());
            labels.push((false, ni));
        }
    }
    let mut edges: Vec<(usize, usize)> = Vec::new();
    // Rail tags per element: (element gid, rail name).
    let mut tags: Vec<(usize, String)> = Vec::new();
    for &ni in &scope_nets {
        let n = &all_nets[ni];
        for &(e, _) in &n.pins {
            if !el_set.contains(&e) {
                continue;
            }
            let eg = gid[&(true, e)];
            if rails.contains(&ni) {
                if !tags.iter().any(|(g, r)| *g == eg && *r == n.name) {
                    tags.push((eg, n.name.clone()));
                }
            } else {
                let ng = gid[&(false, ni)];
                if !edges.contains(&(eg, ng)) {
                    edges.push((eg, ng));
                }
            }
        }
    }
    let pos = layout(labels.len(), &edges, ctx)?;

    // Fit into a canvas.
    let (mut minx, mut miny, mut maxx, mut maxy) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in &pos {
        minx = minx.min(p.0);
        miny = miny.min(p.1);
        maxx = maxx.max(p.0);
        maxy = maxy.max(p.1);
    }
    let w = 1600.0;
    let margin = 90.0;
    let span_x = (maxx - minx).max(1e-6);
    let span_y = (maxy - miny).max(1e-6);
    let scale = ((w - 2.0 * margin) / span_x)
        .min(1400.0 / span_y)
        .min(160.0);
    let h = (span_y * scale + 2.0 * margin + 60.0).max(400.0);
    let px = |p: (f64, f64)| {
        (
            margin + (p.0 - minx) * scale,
            margin + 50.0 + (p.1 - miny) * scale,
        )
    };

    let mut s = String::new();
    let _ = write!(
        s,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{}" viewBox="0 0 {w} {}" font-family="Helvetica, Arial, sans-serif"><rect width="100%" height="100%" fill="#ffffff"/>"##,
        f(h),
        f(h)
    );
    let title = match &opts.scope {
        Some(sc) => format!("subckt {sc}"),
        None => nl
            .title
            .clone()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "top level".into()),
    };
    let _ = write!(
        s,
        r##"<text x="24" y="36" font-size="22" font-weight="bold" fill="#222">{}</text><text x="24" y="60" font-size="14" fill="#666">{} elements · {} nets · rails drawn as tags: {}</text>"##,
        esc(&title),
        els.len(),
        scope_nets.len(),
        esc(&if rails.is_empty() {
            "none".to_string()
        } else {
            let mut r: Vec<String> = rails.iter().map(|&i| all_nets[i].name.clone()).collect();
            r.sort();
            r.join(", ")
        })
    );
    for &(a, b) in &edges {
        let (x1, y1) = px(pos[a]);
        let (x2, y2) = px(pos[b]);
        let _ = write!(
            s,
            r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#9aa4b1" stroke-width="1.6"/>"##,
            f(x1),
            f(y1),
            f(x2),
            f(y2)
        );
    }
    // Rail tags: short stub with label, fanned around the element.
    let mut tag_count: HashMap<usize, usize> = HashMap::new();
    for (g, name) in &tags {
        let k = tag_count.entry(*g).or_insert(0);
        let (x, y) = px(pos[*g]);
        let ang = std::f64::consts::FRAC_PI_2 + (*k as f64) * 0.9;
        *k += 1;
        let (tx, ty) = (x + ang.cos() * 46.0, y + ang.sin() * 40.0);
        let is_gnd = canon(name) == "0";
        let _ = write!(
            s,
            r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#9aa4b1" stroke-width="1.4"/>"##,
            f(x),
            f(y),
            f(tx),
            f(ty)
        );
        if is_gnd {
            for (i, wdt) in [14.0, 9.0, 4.0].iter().enumerate() {
                let yy = ty + i as f64 * 3.5;
                let _ = write!(
                    s,
                    r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#333" stroke-width="1.6"/>"##,
                    f(tx - wdt),
                    f(yy),
                    f(tx + wdt),
                    f(yy)
                );
            }
        } else {
            let tw = 8.0 + name.chars().count() as f64 * 7.0;
            let _ = write!(
                s,
                r##"<rect x="{}" y="{}" width="{}" height="18" rx="3" fill="#fff4d6" stroke="#c9a227"/><text x="{}" y="{}" font-size="12" text-anchor="middle" fill="#6b5410">{}</text>"##,
                f(tx - tw / 2.0),
                f(ty - 9.0),
                f(tw),
                f(tx),
                f(ty + 4.0),
                esc(name)
            );
        }
    }
    for (g, &(is_el, i)) in labels.iter().enumerate() {
        let (x, y) = px(pos[g]);
        if is_el {
            let el = &nl.elements[i];
            let sub = match &el.value {
                Some(v)
                    if v.len() > 10
                        && v.chars().all(|c| c.is_ascii_digit() || ".eE+-".contains(c)) =>
                {
                    v.parse::<f64>()
                        .map(crate::eng)
                        .unwrap_or_else(|_| v.clone())
                }
                Some(v) => v.clone(),
                None => el.model.clone().unwrap_or_default(),
            };
            let sub: String = if sub.chars().count() > 18 {
                format!("{}…", sub.chars().take(17).collect::<String>())
            } else {
                sub
            };
            let tw =
                (el.name.chars().count().max(sub.chars().count()) as f64 * 7.2 + 16.0).max(44.0);
            let _ = write!(
                s,
                r##"<g><title>{} ({})</title><rect x="{}" y="{}" width="{}" height="36" rx="6" fill="{}" stroke="#1f2933" stroke-width="0.8"/><text x="{}" y="{}" font-size="13" font-weight="bold" text-anchor="middle" fill="#fff">{}</text><text x="{}" y="{}" font-size="11" text-anchor="middle" fill="#f3f4f6">{}</text></g>"##,
                esc(&el.name),
                kind_name(el.kind),
                f(x - tw / 2.0),
                f(y - 18.0),
                f(tw),
                kind_color(el.kind),
                f(x),
                f(y - 3.0),
                esc(&el.name),
                f(x),
                f(y + 12.0),
                esc(&sub)
            );
        } else {
            let n = &all_nets[i];
            let fill = if n.is_port { "#e8590c" } else { "#1f2933" };
            let _ = write!(
                s,
                r##"<circle cx="{}" cy="{}" r="5" fill="{}"/><text x="{}" y="{}" font-size="12" fill="{}" paint-order="stroke" stroke="#fff" stroke-width="3">{}</text>"##,
                f(x),
                f(y),
                fill,
                f(x + 8.0),
                f(y - 7.0),
                fill,
                esc(&n.name)
            );
        }
    }
    // Legend.
    let mut lx = 24.0;
    let ly = h - 22.0;
    for (k, label) in [
        ('R', "R"),
        ('C', "C"),
        ('L', "L"),
        ('D', "D"),
        ('M', "Q/M/J"),
        ('V', "V/I"),
        ('E', "E/F/G/H/B"),
        ('X', "X subckt"),
    ] {
        let _ = write!(
            s,
            r##"<rect x="{}" y="{}" width="14" height="14" rx="3" fill="{}"/><text x="{}" y="{}" font-size="12" fill="#444">{}</text>"##,
            f(lx),
            f(ly - 11.0),
            kind_color(k),
            f(lx + 19.0),
            f(ly),
            label
        );
        lx += 30.0 + label.len() as f64 * 7.0;
    }
    let _ = write!(
        s,
        r##"<circle cx="{}" cy="{}" r="5" fill="#1f2933"/><text x="{}" y="{}" font-size="12" fill="#444">net</text><circle cx="{}" cy="{}" r="5" fill="#e8590c"/><text x="{}" y="{}" font-size="12" fill="#444">subckt port</text>"##,
        f(lx + 6.0),
        f(ly - 4.0),
        f(lx + 15.0),
        f(ly),
        f(lx + 60.0),
        f(ly - 4.0),
        f(lx + 69.0),
        f(ly)
    );
    s.push_str("</svg>");
    let mut rail_names: Vec<String> = rails.iter().map(|&i| all_nets[i].name.clone()).collect();
    rail_names.sort();
    Ok((
        s,
        GraphStats {
            elements: els.len(),
            nets: scope_nets.len(),
            rails: rail_names,
        },
    ))
}

/// Deterministic Fruchterman–Reingold layout with initial positions on a spiral; disconnected components drift
/// apart under repulsion but gravity keeps them on the page.
fn layout(n: usize, edges: &[(usize, usize)], ctx: &Ctx) -> Result<Vec<(f64, f64)>, FmtError> {
    let mut p: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            let a = i as f64 * 2.399_963; // golden angle
            let r = (i as f64 + 1.0).sqrt();
            (r * a.cos(), r * a.sin())
        })
        .collect();
    if n <= 1 {
        return Ok(p);
    }
    let k = 1.6;
    let iters = if n > 400 { 220 } else { 400 };
    let mut temp = (n as f64).sqrt();
    let mut disp = vec![(0.0f64, 0.0f64); n];
    for it in 0..iters {
        if it % 20 == 0 {
            ctx.check_deadline()?;
        }
        disp.iter_mut().for_each(|d| *d = (0.0, 0.0));
        for i in 0..n {
            for j in (i + 1)..n {
                let dx = p[i].0 - p[j].0;
                let dy = p[i].1 - p[j].1;
                let d2 = (dx * dx + dy * dy).max(1e-4);
                let fr = k * k / d2;
                disp[i].0 += dx * fr;
                disp[i].1 += dy * fr;
                disp[j].0 -= dx * fr;
                disp[j].1 -= dy * fr;
            }
        }
        for &(a, b) in edges {
            let dx = p[a].0 - p[b].0;
            let dy = p[a].1 - p[b].1;
            let d = (dx * dx + dy * dy).sqrt().max(1e-3);
            let fa = d / k;
            disp[a].0 -= dx * fa;
            disp[a].1 -= dy * fa;
            disp[b].0 += dx * fa;
            disp[b].1 += dy * fa;
        }
        for i in 0..n {
            // Gravity toward the origin.
            disp[i].0 -= p[i].0 * 0.08;
            disp[i].1 -= p[i].1 * 0.08;
            let d = (disp[i].0 * disp[i].0 + disp[i].1 * disp[i].1)
                .sqrt()
                .max(1e-9);
            let m = d.min(temp);
            p[i].0 += disp[i].0 / d * m;
            p[i].1 += disp[i].1 / d * m;
        }
        temp = (temp * 0.985).max(0.02);
    }
    Ok(p)
}
