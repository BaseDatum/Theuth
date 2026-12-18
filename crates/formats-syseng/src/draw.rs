//! SVG diagrams of a `Model`: containment tree, block/interconnection diagram, relation (trace) graph.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;

use crate::model::{Model, Relation};

const FONT: &str = "Helvetica, Arial, sans-serif";

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if (c as u32) < 0x20 => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

/// Rough text width in px for a sans font.
pub fn text_w(s: &str, size: f32) -> f32 {
    s.chars()
        .map(|c| {
            if c.is_uppercase() || c == 'm' || c == 'w' {
                0.68
            } else {
                0.55
            }
        })
        .sum::<f32>()
        * size
}

pub fn fit(s: &str, max_chars: usize) -> String {
    let s = crate::model::squash(s);
    if s.chars().count() <= max_chars {
        s
    } else {
        let t: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{t}…")
    }
}

/// Stable pastel colour per kind.
pub fn kind_color(kind: &str) -> &'static str {
    const P: [&str; 12] = [
        "#dbeafe", "#dcfce7", "#fef3c7", "#fce7f3", "#ede9fe", "#ccfbf1", "#ffedd5", "#e0e7ff",
        "#f3f4f6", "#fae8ff", "#ecfccb", "#cffafe",
    ];
    let k = kind.to_lowercase();
    if k.contains("requirement") || k.contains("spec-object") {
        return "#fee2e2";
    }
    let h = k
        .bytes()
        .fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    P[(h % P.len() as u32) as usize]
}

pub fn edge_color(kind: &str) -> &'static str {
    const P: [&str; 8] = [
        "#2563eb", "#16a34a", "#d97706", "#db2777", "#7c3aed", "#0d9488", "#dc2626", "#4b5563",
    ];
    let k = kind.to_lowercase();
    if k.contains("satisf") {
        return "#16a34a";
    }
    if k.contains("verif") {
        return "#7c3aed";
    }
    if k.contains("alloc") {
        return "#d97706";
    }
    let h = k
        .bytes()
        .fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    P[(h % P.len() as u32) as usize]
}

fn header(w: f32, h: f32) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.0}\" height=\"{h:.0}\" viewBox=\"0 0 {w:.0} {h:.0}\" font-family=\"{FONT}\">\n<rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>\n"
    )
}

/// Options for the tree view.
pub struct TreeOpts<'a> {
    pub roots: Vec<usize>,
    pub max_depth: usize,
    pub max_nodes: usize,
    /// Only these nodes (and nothing else) are drawn when set.
    pub include: Option<&'a HashSet<usize>>,
    /// Fill/stroke override per node (diff highlighting).
    pub highlight: &'a HashMap<usize, &'static str>,
    pub title: String,
}

/// Number of descendants of `i` (restricted to `include` when set).
fn descendants(m: &Model, i: usize, include: Option<&HashSet<usize>>) -> usize {
    let mut n = 0;
    let mut stack: Vec<usize> = m.elements[i].children.clone();
    while let Some(c) = stack.pop() {
        if include.is_some_and(|s| !s.contains(&c)) {
            continue;
        }
        n += 1;
        stack.extend(&m.elements[c].children);
    }
    n
}

/// Indented containment tree laid out in newspaper columns.
pub fn tree_svg(m: &Model, o: &TreeOpts) -> (String, usize) {
    // Flatten depth-first.
    let mut rows: Vec<(usize, usize)> = Vec::new(); // (elem, depth)
    let mut hidden = 0usize;
    let mut stack: Vec<(usize, usize)> = o.roots.iter().rev().map(|&r| (r, 0)).collect();
    while let Some((i, d)) = stack.pop() {
        if o.include.is_some_and(|s| !s.contains(&i)) {
            continue;
        }
        if rows.len() >= o.max_nodes {
            hidden += 1 + descendants(m, i, o.include);
            continue;
        }
        rows.push((i, d));
        if d < o.max_depth {
            for &c in m.elements[i].children.iter().rev() {
                stack.push((c, d + 1));
            }
        } else {
            hidden += descendants(m, i, o.include);
        }
    }
    let row_h = 26.0f32;
    let indent = 20.0f32;
    let per_col = 48usize
        .max((rows.len() as f32 / 4.0).ceil() as usize)
        .min(70);
    let ncols = rows.len().div_ceil(per_col).max(1);
    // Column widths from content.
    let mut col_w = vec![200.0f32; ncols];
    for (k, &(i, d)) in rows.iter().enumerate() {
        let e = &m.elements[i];
        let w = 16.0
            + d as f32 * indent
            + text_w(&fit(&e.kind, 28), 10.0)
            + 14.0
            + text_w(&fit(&e.name, 48), 13.0)
            + 24.0;
        let c = k / per_col;
        col_w[c] = col_w[c].max(w);
    }
    let top = 56.0;
    let width = col_w.iter().sum::<f32>() + 24.0 * ncols as f32 + 24.0;
    let height =
        top + per_col.min(rows.len()).max(1) as f32 * row_h + if hidden > 0 { 40.0 } else { 20.0 };
    let mut s = header(width, height);
    let _ = writeln!(
        s,
        "<text x=\"20\" y=\"32\" font-size=\"18\" font-weight=\"bold\" fill=\"#111827\">{}</text>",
        esc(&o.title)
    );
    let mut x0 = 20.0;
    let mut pos: HashMap<usize, (f32, f32, usize)> = HashMap::new(); // elem -> (x, y, col)
    for (c, cw) in col_w.iter().enumerate() {
        if c > 0 {
            let _ = writeln!(
                s,
                "<line x1=\"{:.1}\" y1=\"{top}\" x2=\"{:.1}\" y2=\"{:.1}\" stroke=\"#e5e7eb\"/>",
                x0 - 12.0,
                x0 - 12.0,
                height - 10.0
            );
        }
        for (k, &(i, d)) in rows.iter().enumerate().skip(c * per_col).take(per_col) {
            let y = top + (k - c * per_col) as f32 * row_h;
            let x = x0 + d as f32 * indent;
            pos.insert(i, (x, y, c));
            let e = &m.elements[i];
            // Elbow from parent when the parent is in this column.
            if let Some(p) = e.parent {
                if let Some(&(px, py, pc)) = pos.get(&p) {
                    if pc == c {
                        let _ = writeln!(
                            s,
                            "<path d=\"M{:.1} {:.1} V{:.1} H{:.1}\" fill=\"none\" stroke=\"#9ca3af\" stroke-width=\"1\"/>",
                            px + 6.0,
                            py + 18.0,
                            y + 11.0,
                            x - 2.0
                        );
                    }
                }
            }
            let kind = fit(&e.kind, 28);
            let kw = text_w(&kind, 10.0) + 10.0;
            let fill = o
                .highlight
                .get(&i)
                .copied()
                .unwrap_or_else(|| kind_color(&e.kind));
            let stroke = if o.highlight.contains_key(&i) {
                "#111827"
            } else {
                "#cbd5e1"
            };
            let _ = writeln!(
                s,
                "<rect x=\"{x:.1}\" y=\"{:.1}\" width=\"{kw:.1}\" height=\"18\" rx=\"4\" fill=\"{fill}\" stroke=\"{stroke}\"/><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10\" fill=\"#374151\">{}</text>",
                y + 2.0,
                x + 5.0,
                y + 15.0,
                esc(&kind)
            );
            let name = if e.name.is_empty() {
                fit(&e.id, 48)
            } else {
                fit(&e.name, 48)
            };
            let more = if d >= o.max_depth && !e.children.is_empty() {
                format!("  (+{})", e.children.len())
            } else {
                String::new()
            };
            let _ = writeln!(
                s,
                "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"13\" fill=\"#111827\">{}<tspan fill=\"#6b7280\">{}</tspan></text>",
                x + kw + 6.0,
                y + 15.5,
                esc(&name),
                esc(&more)
            );
        }
        x0 += cw + 24.0;
    }
    if hidden > 0 {
        let _ = writeln!(
            s,
            "<text x=\"20\" y=\"{:.1}\" font-size=\"12\" fill=\"#6b7280\">… {hidden} more elements not shown (raise max_nodes/depth or pick an element)</text>",
            height - 14.0
        );
    }
    s.push_str("</svg>\n");
    (s, rows.len())
}

struct BoxPos {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Interconnection diagram: the children blocks of `owner` as boxes, connections between them as edges with ports.
pub fn block_svg(m: &Model, owner: usize, blocks: &[usize], title: &str) -> (String, usize) {
    let set: HashSet<usize> = blocks.iter().copied().collect();
    // Lift each link end to the block (child of owner) that contains it.
    let lift = |mut i: usize| -> Option<(usize, Vec<String>)> {
        let mut via = Vec::new();
        loop {
            if set.contains(&i) {
                via.reverse();
                return Some((i, via));
            }
            via.push(m.elements[i].name.clone());
            i = m.elements[i].parent?;
        }
    };
    struct E {
        a: usize,
        b: usize,
        pa: Option<String>,
        pb: Option<String>,
        kind: String,
        label: String,
    }
    let mut edges: Vec<E> = Vec::new();
    for l in &m.links {
        let (Some((a, va)), Some((b, vb))) = (lift(l.a.block), lift(l.b.block)) else {
            continue;
        };
        if a == b {
            continue;
        }
        let join = |mut v: Vec<String>, p: &Option<String>| {
            if let Some(p) = p {
                v.push(p.clone());
            }
            if v.is_empty() {
                None
            } else {
                Some(v.join("."))
            }
        };
        edges.push(E {
            a,
            b,
            pa: join(va, &l.a.port),
            pb: join(vb, &l.b.port),
            kind: l.kind.clone(),
            label: l.label.clone(),
        });
    }
    // Order blocks: BFS over connectivity from the most connected block, isolated blocks last.
    let mut deg: HashMap<usize, usize> = HashMap::new();
    let mut adj: HashMap<usize, Vec<usize>> = HashMap::new();
    for e in &edges {
        *deg.entry(e.a).or_default() += 1;
        *deg.entry(e.b).or_default() += 1;
        adj.entry(e.a).or_default().push(e.b);
        adj.entry(e.b).or_default().push(e.a);
    }
    let mut order: Vec<usize> = Vec::new();
    let mut seen = HashSet::new();
    let mut by_deg: Vec<usize> = blocks.to_vec();
    by_deg.sort_by_key(|b| std::cmp::Reverse(deg.get(b).copied().unwrap_or(0)));
    for &start in &by_deg {
        if !seen.insert(start) {
            continue;
        }
        let mut q = std::collections::VecDeque::from([start]);
        while let Some(n) = q.pop_front() {
            order.push(n);
            let mut nb = adj.get(&n).cloned().unwrap_or_default();
            nb.sort_by_key(|b| std::cmp::Reverse(deg.get(b).copied().unwrap_or(0)));
            for x in nb {
                if seen.insert(x) {
                    q.push_back(x);
                }
            }
        }
    }
    let n = order.len().max(1);
    let cols = ((n as f32 * 1.6).sqrt().ceil() as usize).clamp(1, 6);
    let grid: HashMap<usize, (usize, usize)> = order
        .iter()
        .enumerate()
        .map(|(k, &b)| (b, (k / cols, k % cols)))
        .collect();
    // Ports per block, placed on the side facing the blocks they connect to.
    let mut votes: HashMap<(usize, String), i32> = HashMap::new();
    let mut seq: Vec<(usize, String)> = Vec::new();
    for e in &edges {
        for (b, p, other) in [(e.a, &e.pa, e.b), (e.b, &e.pb, e.a)] {
            if let Some(p) = p {
                let key = (b, p.clone());
                if !votes.contains_key(&key) {
                    seq.push(key.clone());
                }
                let (cb, co) = (grid[&b].1, grid[&other].1);
                *votes.entry(key).or_default() += (co as i32 - cb as i32).signum();
            }
        }
    }
    let mut ports: HashMap<usize, (Vec<String>, Vec<String>)> = HashMap::new();
    for (b, p) in seq {
        let v = votes[&(b, p.clone())];
        let entry = ports.entry(b).or_default();
        if v > 0 || (v == 0 && entry.1.len() < entry.0.len()) {
            entry.1.push(p);
        } else {
            entry.0.push(p);
        }
    }
    let bw = 250.0f32;
    let gx = 170.0f32;
    let gy = 110.0f32;
    let mut rows_h: Vec<f32> = Vec::new();
    for (k, b) in order.iter().enumerate() {
        let np = ports.get(b).map_or(0, |(l, r)| l.len().max(r.len()));
        let h = 64.0f32.max(50.0 + np as f32 * 22.0);
        let r = k / cols;
        if rows_h.len() <= r {
            rows_h.push(0.0);
        }
        rows_h[r] = rows_h[r].max(h);
    }
    let margin = 50.0;
    let top = 90.0;
    let mut pos: HashMap<usize, BoxPos> = HashMap::new();
    for (k, &b) in order.iter().enumerate() {
        let (r, c) = (k / cols, k % cols);
        let y = top + 30.0 + rows_h[..r].iter().sum::<f32>() + r as f32 * gy;
        let x = margin + 30.0 + c as f32 * (bw + gx);
        pos.insert(
            b,
            BoxPos {
                x,
                y,
                w: bw,
                h: rows_h[r],
            },
        );
    }
    let width = margin * 2.0 + 60.0 + cols.min(n) as f32 * (bw + gx) - gx;
    let inner_h = rows_h.iter().sum::<f32>() + (rows_h.len().saturating_sub(1)) as f32 * gy + 60.0;
    let legend_kinds: BTreeMap<String, ()> = edges.iter().map(|e| (e.kind.clone(), ())).collect();
    let height = top + inner_h + 70.0 + 20.0 * legend_kinds.len().div_ceil(4) as f32;
    let width = width.max(700.0);
    let mut s = header(width, height);
    let oe = &m.elements[owner];
    let _ = writeln!(s, "<text x=\"{margin}\" y=\"36\" font-size=\"20\" font-weight=\"bold\" fill=\"#111827\">{}</text>", esc(title));
    let _ = writeln!(
        s,
        "<rect x=\"{margin}\" y=\"{}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"10\" fill=\"#f8fafc\" stroke=\"#334155\" stroke-width=\"2\"/>",
        top - 30.0,
        width - 2.0 * margin,
        inner_h + 30.0
    );
    let _ = writeln!(
        s,
        "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"14\" fill=\"#334155\">«{}» <tspan font-weight=\"bold\">{}</tspan></text>",
        margin + 14.0,
        top - 8.0,
        esc(&oe.kind),
        esc(&fit(&oe.name, 80))
    );
    // Port anchors: (x, y, outward direction x).
    let mut port_xy: HashMap<(usize, String), (f32, f32, f32)> = HashMap::new();
    for (&b, (left, right)) in &ports {
        let p = &pos[&b];
        for (k, name) in left.iter().enumerate() {
            port_xy.insert((b, name.clone()), (p.x, p.y + 50.0 + k as f32 * 22.0, -1.0));
        }
        for (k, name) in right.iter().enumerate() {
            port_xy.insert(
                (b, name.clone()),
                (p.x + p.w, p.y + 50.0 + k as f32 * 22.0, 1.0),
            );
        }
    }
    // Anchor on the box border (or its port) with the outward direction (dx, dy).
    let anchor = |b: usize, port: &Option<String>, toward: (f32, f32)| -> (f32, f32, f32, f32) {
        if let Some(p) = port {
            if let Some(&(x, y, d)) = port_xy.get(&(b, p.clone())) {
                return (x, y, d, 0.0);
            }
        }
        let p = &pos[&b];
        let (cx, cy) = (p.x + p.w / 2.0, p.y + p.h / 2.0);
        let (dx, dy) = (toward.0 - cx, toward.1 - cy);
        if dx.abs() * p.h > dy.abs() * p.w {
            if dx > 0.0 {
                (p.x + p.w, cy, 1.0, 0.0)
            } else {
                (p.x, cy, -1.0, 0.0)
            }
        } else if dy > 0.0 {
            (cx, p.y + p.h, 0.0, 1.0)
        } else {
            (cx, p.y, 0.0, -1.0)
        }
    };
    let mut labels = String::new();
    // Parallel edges between the same pair get offset.
    let mut pair_n: HashMap<(usize, usize), usize> = HashMap::new();
    for e in &edges {
        let pa = &pos[&e.a];
        let pb = &pos[&e.b];
        let ca = (pa.x + pa.w / 2.0, pa.y + pa.h / 2.0);
        let cb = (pb.x + pb.w / 2.0, pb.y + pb.h / 2.0);
        let (x1, y1, dx1, dy1) = anchor(e.a, &e.pa, cb);
        let (x2, y2, dx2, dy2) = anchor(e.b, &e.pb, ca);
        let key = (e.a.min(e.b), e.a.max(e.b));
        let k = *pair_n.entry(key).and_modify(|v| *v += 1).or_insert(0);
        let off = if k == 0 {
            0.0
        } else {
            (k as f32).copysign(if k.is_multiple_of(2) { 1.0 } else { -1.0 }) * 18.0
        };
        let col = edge_color(&e.kind);
        let reach = ((x2 - x1).abs() / 2.0).clamp(50.0, 220.0);
        let (mut c1, mut c2) = (
            (x1 + dx1 * reach, y1 + dy1 * reach),
            (x2 + dx2 * reach, y2 + dy2 * reach),
        );
        // Same row, not neighbours: arc over the boxes in between.
        let (ga, gb) = (grid[&e.a], grid[&e.b]);
        let skip_row = ga.0 == gb.0 && ga.1.abs_diff(gb.1) > 1;
        if skip_row {
            let lift = pa.y.min(pb.y) - 40.0 - 14.0 * k as f32;
            c1 = (x1 + dx1 * 60.0, lift);
            c2 = (x2 + dx2 * 60.0, lift);
        }
        let _ = writeln!(
            s,
            "<path d=\"M{x1:.1} {y1:.1} C{:.1} {:.1} {:.1} {:.1} {x2:.1} {y2:.1}\" fill=\"none\" stroke=\"{col}\" stroke-width=\"2\" opacity=\"0.85\"/>",
            c1.0, c1.1, c2.0, c2.1
        );
        // Label at the curve midpoint (cubic at t = 0.5).
        let mx = 0.125 * x1 + 0.375 * c1.0 + 0.375 * c2.0 + 0.125 * x2;
        let my = 0.125 * y1 + 0.375 * c1.1 + 0.375 * c2.1 + 0.125 * y2 + off;
        if !e.label.is_empty() {
            let t = fit(&e.label, 28);
            let tw = text_w(&t, 11.0) + 8.0;
            let _ = writeln!(
                labels,
                "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{tw:.1}\" height=\"16\" rx=\"3\" fill=\"#ffffff\" stroke=\"{col}\" stroke-width=\"0.6\"/><text x=\"{mx:.1}\" y=\"{:.1}\" font-size=\"11\" text-anchor=\"middle\" fill=\"{col}\">{}</text>",
                mx - tw / 2.0,
                my - 9.0,
                my + 3.0,
                esc(&t)
            );
        }
    }
    for (&b, p) in &pos {
        let e = &m.elements[b];
        let _ = writeln!(
            s,
            "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"6\" fill=\"{}\" stroke=\"#1f2937\" stroke-width=\"1.5\"/>",
            p.x,
            p.y,
            p.w,
            p.h,
            kind_color(&e.kind)
        );
        let _ = writeln!(
            s,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10\" text-anchor=\"middle\" fill=\"#4b5563\">«{}»</text><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"14\" font-weight=\"bold\" text-anchor=\"middle\" fill=\"#111827\">{}</text>",
            p.x + p.w / 2.0,
            p.y + 16.0,
            esc(&fit(&e.kind, 34)),
            p.x + p.w / 2.0,
            p.y + 34.0,
            esc(&fit(&e.name, 28))
        );
    }
    for ((b, name), (x, y, _)) in &port_xy {
        let p = &pos[b];
        let right = (*x - (p.x + p.w)).abs() < 0.5;
        let t = fit(name, 22);
        let (tx, anchor) = if right {
            (x - 9.0, "end")
        } else {
            (x + 9.0, "start")
        };
        let _ = writeln!(
            s,
            "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"10\" height=\"10\" fill=\"#ffffff\" stroke=\"#1f2937\" stroke-width=\"1.3\"/><text x=\"{tx:.1}\" y=\"{:.1}\" font-size=\"10\" text-anchor=\"{anchor}\" fill=\"#1f2937\">{}</text>",
            x - 5.0,
            y - 5.0,
            y + 3.5,
            esc(&t)
        );
    }
    s.push_str(&labels);
    // Legend.
    let ly = top + inner_h + 30.0;
    for (k, kind) in legend_kinds.keys().enumerate() {
        let x = margin + (k % 4) as f32 * 260.0;
        let y = ly + (k / 4) as f32 * 20.0;
        let col = edge_color(kind);
        let _ = writeln!(
            s,
            "<line x1=\"{x:.1}\" y1=\"{y:.1}\" x2=\"{:.1}\" y2=\"{y:.1}\" stroke=\"{col}\" stroke-width=\"3\"/><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"12\" fill=\"#374151\">{}</text>",
            x + 28.0,
            x + 36.0,
            y + 4.0,
            esc(kind)
        );
    }
    if edges.is_empty() {
        let _ = writeln!(s, "<text x=\"{margin}\" y=\"{ly:.1}\" font-size=\"12\" fill=\"#6b7280\">no connections between these blocks</text>");
    }
    s.push_str("</svg>\n");
    (s, edges.len())
}

/// Layered left-to-right graph of `rels` (trace graph).
pub fn graph_svg(
    m: &Model,
    rels: &[&Relation],
    title: &str,
    max_nodes: usize,
) -> (String, usize, bool) {
    let mut nodes: Vec<usize> = Vec::new();
    let mut seen = HashSet::new();
    let mut kept: Vec<&Relation> = Vec::new();
    let mut truncated = false;
    for r in rels {
        let new = [r.source, r.target]
            .iter()
            .filter(|n| !seen.contains(*n))
            .count();
        if nodes.len() + new > max_nodes {
            truncated = true;
            continue;
        }
        for n in [r.source, r.target] {
            if seen.insert(n) {
                nodes.push(n);
            }
        }
        kept.push(r);
    }
    // Longest-path layering; edges that close a cycle are ignored for layering.
    let mut layer: HashMap<usize, usize> = nodes.iter().map(|&n| (n, 0)).collect();
    for _ in 0..nodes.len().min(60) {
        let mut changed = false;
        for r in &kept {
            if r.source == r.target {
                continue;
            }
            let ls = layer[&r.source];
            if layer[&r.target] < ls + 1 && ls + 1 < nodes.len().min(40) {
                layer.insert(r.target, ls + 1);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let nl = layer.values().copied().max().unwrap_or(0) + 1;
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); nl];
    for &n in &nodes {
        layers[layer[&n]].push(n);
    }
    // Barycentre ordering, two sweeps.
    let mut idx: HashMap<usize, f32> = HashMap::new();
    for l in &layers {
        for (k, &n) in l.iter().enumerate() {
            idx.insert(n, k as f32);
        }
    }
    for _ in 0..2 {
        for l in layers.iter_mut().skip(1) {
            let mut keyed: Vec<(f32, usize)> = l
                .iter()
                .map(|&n| {
                    let ps: Vec<f32> = kept
                        .iter()
                        .filter(|r| r.target == n && r.source != n)
                        .filter_map(|r| idx.get(&r.source).copied())
                        .collect();
                    let k = if ps.is_empty() {
                        idx[&n]
                    } else {
                        ps.iter().sum::<f32>() / ps.len() as f32
                    };
                    (k, n)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
            *l = keyed.into_iter().map(|(_, n)| n).collect();
            for (k, &n) in l.iter().enumerate() {
                idx.insert(n, k as f32);
            }
        }
    }
    let bw = 250.0f32;
    let bh = 48.0f32;
    let gx = 170.0f32;
    let gy = 22.0f32;
    let top = 70.0f32;
    let max_rows = layers.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let col_h = |n: usize| n as f32 * (bh + gy);
    let inner_h = col_h(max_rows);
    let mut pos: HashMap<usize, (f32, f32)> = HashMap::new();
    for (li, l) in layers.iter().enumerate() {
        let off = (inner_h - col_h(l.len())) / 2.0;
        for (k, &n) in l.iter().enumerate() {
            pos.insert(
                n,
                (
                    40.0 + li as f32 * (bw + gx),
                    top + off + k as f32 * (bh + gy),
                ),
            );
        }
    }
    let kinds: BTreeMap<String, ()> = kept.iter().map(|r| (r.kind.clone(), ())).collect();
    let width = (80.0 + nl as f32 * (bw + gx) - gx).max(700.0);
    let height = top + inner_h + 50.0 + 20.0 * kinds.len().div_ceil(3) as f32;
    let mut s = header(width, height);
    let _ = writeln!(
        s,
        "<text x=\"40\" y=\"38\" font-size=\"20\" font-weight=\"bold\" fill=\"#111827\">{}</text>",
        esc(title)
    );
    s.push_str("<defs>");
    for k in kinds.keys() {
        let c = edge_color(k);
        let _ = write!(
            s,
            "<marker id=\"a{}\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"7\" markerHeight=\"7\" orient=\"auto\"><path d=\"M0 0 L10 5 L0 10 z\" fill=\"{c}\"/></marker>",
            &c[1..]
        );
    }
    s.push_str("</defs>\n");
    let mut labels = String::new();
    for r in &kept {
        let (sx, sy) = pos[&r.source];
        let (tx, ty) = pos[&r.target];
        let c = edge_color(&r.kind);
        let (x1, y1, x2, y2) = if tx > sx {
            (sx + bw, sy + bh / 2.0, tx, ty + bh / 2.0)
        } else if tx < sx {
            (sx, sy + bh / 2.0, tx + bw, ty + bh / 2.0)
        } else {
            (sx + bw, sy + bh / 2.0, tx + bw, ty + bh / 2.0)
        };
        let dx = if (x1 - x2).abs() < 1.0 {
            80.0
        } else {
            (x2 - x1) / 2.0
        };
        let _ = writeln!(
            s,
            "<path d=\"M{x1:.1} {y1:.1} C{:.1} {y1:.1} {:.1} {y2:.1} {x2:.1} {y2:.1}\" fill=\"none\" stroke=\"{c}\" stroke-width=\"1.6\" marker-end=\"url(#a{})\"/>",
            x1 + dx,
            x2 - if (x1 - x2).abs() < 1.0 { -80.0 } else { dx },
            &c[1..]
        );
        let t = fit(r.label.as_deref().unwrap_or(&r.kind), 22);
        let (mx, my) = (
            (x1 + x2) / 2.0 + if (x1 - x2).abs() < 1.0 { 60.0 } else { 0.0 },
            (y1 + y2) / 2.0,
        );
        let tw = text_w(&t, 10.0) + 6.0;
        let _ = writeln!(
            labels,
            "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{tw:.1}\" height=\"14\" rx=\"3\" fill=\"#ffffff\" opacity=\"0.9\"/><text x=\"{mx:.1}\" y=\"{:.1}\" font-size=\"10\" text-anchor=\"middle\" fill=\"{c}\">{}</text>",
            mx - tw / 2.0,
            my - 8.0,
            my + 2.5,
            esc(&t)
        );
    }
    for &n in &nodes {
        let (x, y) = pos[&n];
        let e = &m.elements[n];
        let name = if e.name.is_empty() { &e.id } else { &e.name };
        let _ = writeln!(
            s,
            "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{bw}\" height=\"{bh}\" rx=\"6\" fill=\"{}\" stroke=\"#1f2937\" stroke-width=\"1.2\"/><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"13\" font-weight=\"bold\" fill=\"#111827\">{}</text><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"10\" fill=\"#4b5563\">«{}»</text>",
            kind_color(&e.kind),
            x + 10.0,
            y + 20.0,
            esc(&fit(name, 32)),
            x + 10.0,
            y + 38.0,
            esc(&fit(&e.kind, 40))
        );
    }
    s.push_str(&labels);
    let ly = top + inner_h + 30.0;
    for (k, kind) in kinds.keys().enumerate() {
        let x = 40.0 + (k % 3) as f32 * 300.0;
        let y = ly + (k / 3) as f32 * 20.0;
        let c = edge_color(kind);
        let _ = writeln!(
            s,
            "<line x1=\"{x:.1}\" y1=\"{y:.1}\" x2=\"{:.1}\" y2=\"{y:.1}\" stroke=\"{c}\" stroke-width=\"3\"/><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"12\" fill=\"#374151\">{}</text>",
            x + 28.0,
            x + 36.0,
            y + 4.0,
            esc(&fit(kind, 40))
        );
    }
    if kept.is_empty() {
        let _ = writeln!(s, "<text x=\"40\" y=\"{:.1}\" font-size=\"13\" fill=\"#6b7280\">no trace relations</text>", top + 10.0);
    }
    s.push_str("</svg>\n");
    (s, nodes.len(), truncated)
}
