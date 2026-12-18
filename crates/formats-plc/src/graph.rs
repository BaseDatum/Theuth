//! Layered (left-to-right) directed-graph drawing used for POU call graphs.

use crate::esc;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

#[derive(Debug, Clone)]
pub struct GNode {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    /// program | function_block | function | method | action | class | library | task | other
    pub kind: String,
}

/// Diff marking for a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Added,
    Removed,
    Changed,
}

fn colors(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "program" => ("#dbeafe", "#1d4ed8"),
        "function_block" => ("#ede9fe", "#6d28d9"),
        "function" => ("#dcfce7", "#15803d"),
        "method" | "action" => ("#ccfbf1", "#0f766e"),
        "class" | "interface" => ("#fae8ff", "#a21caf"),
        "task" => ("#ffedd5", "#c2410c"),
        "library" => ("#f3f4f6", "#6b7280"),
        _ => ("#f9fafb", "#374151"),
    }
}

/// Draw `nodes` and `edges` (from id, to id, label) as SVG.
pub fn layered_svg(
    title: &str,
    nodes: &[GNode],
    edges: &[(String, String, String)],
    marks: &HashMap<String, Mark>,
) -> String {
    let idx: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let n = nodes.len();
    let es: Vec<(usize, usize, &str)> = edges
        .iter()
        .filter_map(|(a, b, l)| Some((*idx.get(a.as_str())?, *idx.get(b.as_str())?, l.as_str())))
        .filter(|(a, b, _)| a != b)
        .collect();
    // Longest-path ranks with a cap (cycles stop growing at n).
    let mut rank = vec![0usize; n];
    for (i, nd) in nodes.iter().enumerate() {
        if nd.kind != "task" {
            rank[i] = 1;
        }
    }
    for _ in 0..n.min(64) {
        let mut changed = false;
        for &(a, b, _) in &es {
            if rank[b] < rank[a] + 1 && rank[a] < n {
                rank[b] = rank[a] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // Library nodes go in the last column so the graph reads user code → library.
    let max_user = nodes
        .iter()
        .enumerate()
        .filter(|(_, d)| d.kind != "library")
        .map(|(i, _)| rank[i])
        .max()
        .unwrap_or(0);
    for (i, d) in nodes.iter().enumerate() {
        if d.kind == "library" {
            rank[i] = max_user + 1;
        }
    }
    let mut used: Vec<usize> = rank.clone();
    used.sort_unstable();
    used.dedup();
    let col_of: HashMap<usize, usize> = used.iter().enumerate().map(|(c, r)| (*r, c)).collect();
    let mut cols: Vec<Vec<usize>> = vec![Vec::new(); used.len()];
    for i in 0..n {
        cols[col_of[&rank[i]]].push(i);
    }
    // Barycentre ordering, a few sweeps.
    let mut pos = vec![0.0f64; n];
    for col in &cols {
        for (k, &i) in col.iter().enumerate() {
            pos[i] = k as f64;
        }
    }
    for _ in 0..4 {
        for col in cols.iter_mut().skip(1) {
            let mut keyed: Vec<(f64, usize)> = col
                .iter()
                .map(|&i| {
                    let preds: Vec<f64> =
                        es.iter().filter(|e| e.1 == i).map(|e| pos[e.0]).collect();
                    let k = if preds.is_empty() {
                        pos[i]
                    } else {
                        preds.iter().sum::<f64>() / preds.len() as f64
                    };
                    (k, i)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
            *col = keyed.into_iter().map(|(_, i)| i).collect();
            for (k, &i) in col.iter().enumerate() {
                pos[i] = k as f64;
            }
        }
    }
    let (nh, vgap, hgap, pad, top) = (46.0, 18.0, 90.0, 30.0, 60.0);
    let widths: Vec<f64> = nodes
        .iter()
        .map(|d| {
            (crate::text_width(&d.title, 14.0, true).max(crate::text_width(
                &d.subtitle,
                11.0,
                false,
            )) + 28.0)
                .clamp(110.0, 420.0)
        })
        .collect();
    let mut x = pad;
    let mut xy = vec![(0.0, 0.0); n];
    let max_rows = cols.iter().map(Vec::len).max().unwrap_or(1);
    let total_h = max_rows as f64 * (nh + vgap);
    for col in &cols {
        let cw = col.iter().map(|&i| widths[i]).fold(0.0, f64::max);
        let col_h = col.len() as f64 * (nh + vgap);
        let y0 = top + (total_h - col_h) / 2.0;
        for (k, &i) in col.iter().enumerate() {
            xy[i] = (x + (cw - widths[i]) / 2.0, y0 + k as f64 * (nh + vgap));
        }
        x += cw + hgap;
    }
    let w = (x - hgap + pad).max(520.0);
    let h = top + total_h + pad + 30.0;
    let mut s = String::new();
    let _ = write!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" font-family="Helvetica, Arial, sans-serif">"#
    );
    let _ = write!(
        s,
        r##"<rect width="{w}" height="{h}" fill="#ffffff"/><text x="{pad}" y="34" font-size="20" font-weight="bold" fill="#111827">{}</text>"##,
        esc(title)
    );
    s.push_str(r##"<defs><marker id="arr" markerWidth="10" markerHeight="10" refX="9" refY="5" orient="auto"><path d="M0,0 L10,5 L0,10 z" fill="#4b5563"/></marker></defs>"##);
    for &(a, b, label) in &es {
        let (ax, ay) = (xy[a].0 + widths[a], xy[a].1 + nh / 2.0);
        let (bx, by) = (xy[b].0, xy[b].1 + nh / 2.0);
        let path = if bx > ax {
            let dx = (bx - ax) / 2.0;
            format!(
                "M{ax:.1},{ay:.1} C{:.1},{ay:.1} {:.1},{by:.1} {bx:.1},{by:.1}",
                ax + dx,
                bx - dx
            )
        } else {
            // Back edge (recursion / cycle): loop below.
            let (sx, sy) = (xy[a].0 + widths[a] / 2.0, xy[a].1 + nh);
            let (tx, ty) = (xy[b].0 + widths[b] / 2.0, xy[b].1 + nh);
            let low = sy.max(ty) + 40.0;
            format!("M{sx:.1},{sy:.1} C{sx:.1},{low:.1} {tx:.1},{low:.1} {tx:.1},{ty:.1}")
        };
        let dash = if nodes[b].kind == "library" {
            r#" stroke-dasharray="5 4""#
        } else {
            ""
        };
        let _ = write!(
            s,
            r##"<path d="{path}" fill="none" stroke="#4b5563" stroke-width="1.5"{dash} marker-end="url(#arr)"/>"##
        );
        if !label.is_empty() {
            // Label just after the source, where edges have not fanned in yet.
            let _ = write!(
                s,
                r##"<text x="{:.1}" y="{:.1}" font-size="11" fill="#6b7280">{}</text>"##,
                ax + 6.0,
                ay - 6.0,
                esc(label)
            );
        }
    }
    for (i, d) in nodes.iter().enumerate() {
        let (fill, stroke) = colors(&d.kind);
        let (mut fill, mut stroke, mut sw) = (fill, stroke, 1.6);
        match marks.get(&d.id) {
            Some(Mark::Added) => (fill, stroke, sw) = ("#bbf7d0", "#15803d", 3.0),
            Some(Mark::Removed) => (fill, stroke, sw) = ("#fecaca", "#b91c1c", 3.0),
            Some(Mark::Changed) => (fill, stroke, sw) = ("#fde68a", "#b45309", 3.0),
            None => {}
        }
        let dash = if d.kind == "library" {
            r#" stroke-dasharray="5 3""#
        } else {
            ""
        };
        let (x, y) = xy[i];
        let _ = write!(
            s,
            r#"<rect x="{x:.1}" y="{y:.1}" width="{:.1}" height="{nh}" rx="8" fill="{fill}" stroke="{stroke}" stroke-width="{sw}"{dash}/>"#,
            widths[i]
        );
        let _ = write!(
            s,
            r##"<text x="{:.1}" y="{:.1}" font-size="14" font-weight="bold" text-anchor="middle" fill="#111827">{}</text>"##,
            x + widths[i] / 2.0,
            y + 20.0,
            esc(&d.title)
        );
        let _ = write!(
            s,
            r#"<text x="{:.1}" y="{:.1}" font-size="11" text-anchor="middle" fill="{stroke}">{}</text>"#,
            x + widths[i] / 2.0,
            y + 36.0,
            esc(&d.subtitle)
        );
    }
    // Legend.
    let mut lx = pad;
    let ly = h - 22.0;
    let kinds: BTreeMap<&str, ()> = nodes.iter().map(|d| (d.kind.as_str(), ())).collect();
    for k in kinds.keys() {
        let (fill, stroke) = colors(k);
        let _ = write!(
            s,
            r##"<rect x="{lx}" y="{}" width="14" height="14" rx="3" fill="{fill}" stroke="{stroke}"/><text x="{}" y="{ly}" font-size="12" fill="#374151">{}</text>"##,
            ly - 11.0,
            lx + 19.0,
            esc(&k.replace('_', " "))
        );
        lx += 30.0 + crate::text_width(k, 12.0, false);
    }
    if !marks.is_empty() {
        for (label, fill, stroke) in [
            ("added", "#bbf7d0", "#15803d"),
            ("removed", "#fecaca", "#b91c1c"),
            ("changed", "#fde68a", "#b45309"),
        ] {
            let _ = write!(
                s,
                r##"<rect x="{lx}" y="{}" width="14" height="14" rx="3" fill="{fill}" stroke="{stroke}" stroke-width="2"/><text x="{}" y="{ly}" font-size="12" fill="#374151">{label}</text>"##,
                ly - 11.0,
                lx + 19.0
            );
            lx += 30.0 + crate::text_width(label, 12.0, false);
        }
    }
    s.push_str("</svg>");
    s
}
