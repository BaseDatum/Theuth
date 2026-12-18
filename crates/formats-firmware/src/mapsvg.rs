//! Address-ordered memory-map diagrams (ELF segments/sections, SVD peripherals, HEX ranges).
//!
//! Address space is drawn top to bottom in ascending order. Row heights grow with the log of
//! the interval size so that a 16-byte section and a 1 MiB section are both legible, and
//! address ranges nothing covers are collapsed into labelled gap rows.

use crate::{hex, human, xml_esc};
use std::collections::HashMap;

pub struct Block {
    pub start: u64,
    pub size: u64,
    pub label: String,
    /// Extra text shown after the size (flags, group, ...).
    pub sub: String,
    pub fill: &'static str,
    pub stroke: &'static str,
}

pub struct Lane {
    pub title: String,
    pub weight: f32,
    pub blocks: Vec<Block>,
}

/// Fill/stroke pairs.
pub const CODE: (&str, &str) = ("#c6dbef", "#2b5c8a");
pub const RODATA: (&str, &str) = ("#c7e9e5", "#2a7a70");
pub const DATA: (&str, &str) = ("#fdd9b5", "#b0621a");
pub const BSS: (&str, &str) = ("#f9cfd0", "#a83a3e");
pub const OTHER: (&str, &str) = ("#e3e3e3", "#6b6b6b");
pub const ADDED: (&str, &str) = ("#c7ecc1", "#2e7d32");
pub const REMOVED: (&str, &str) = ("#f9cfd0", "#a83a3e");
pub const CHANGED: (&str, &str) = ("#ffe9a8", "#a07800");
/// Palette for categorical colouring (peripheral groups).
pub const PALETTE: [(&str, &str); 10] = [
    ("#c6dbef", "#2b5c8a"),
    ("#fdd9b5", "#b0621a"),
    ("#c7e9e5", "#2a7a70"),
    ("#e2d4f0", "#5e3c8a"),
    ("#f9cfd0", "#a83a3e"),
    ("#d9ecc4", "#4f7a24"),
    ("#fbe6a8", "#8a6d00"),
    ("#d6d6ef", "#3c3c8a"),
    ("#f2d0e4", "#8a2d62"),
    ("#e3e3e3", "#6b6b6b"),
];

pub fn palette(key: &str) -> (&'static str, &'static str) {
    let h = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    });
    PALETTE[(h % PALETTE.len() as u64) as usize]
}

const W: f32 = 1000.0;
const ADDR_X: f32 = 118.0;
const LANES_X0: f32 = 132.0;
const LANES_X1: f32 = W - 16.0;
const GUTTER: f32 = 10.0;
const GAP_H: f32 = 20.0;

enum Row {
    Covered {
        start: u64,
        end: u64,
        y: f32,
        h: f32,
    },
    Gap {
        start: u64,
        end: u64,
        y: f32,
    },
}

fn row_h(size: u64) -> f32 {
    (22.0 + 9.0 * ((1.0 + size as f64 / 64.0).log2() as f32)).clamp(22.0, 110.0)
}

fn fit(s: &str, width: f32, font: f32) -> String {
    let max = ((width / (font * 0.58)).floor() as usize).max(1);
    if s.chars().count() <= max {
        s.to_string()
    } else if max <= 1 {
        "…".into()
    } else {
        s.chars().take(max - 1).collect::<String>() + "…"
    }
}

/// Render the map. `legend` is `(label, fill, stroke)`.
pub fn memory_map_svg(
    title: &str,
    subtitle: &str,
    lanes: &[Lane],
    legend: &[(String, &str, &str)],
) -> String {
    memory_map_svg_aligned(title, subtitle, lanes, legend, &[])
}

/// Like [`memory_map_svg`], but rows also follow the blocks of `ghost` lanes (not drawn), so two
/// maps rendered against each other's blocks share identical row geometry for a compare pair.
pub fn memory_map_svg_aligned(
    title: &str,
    subtitle: &str,
    lanes: &[Lane],
    legend: &[(String, &str, &str)],
    ghost: &[Lane],
) -> String {
    let all = || {
        lanes
            .iter()
            .chain(ghost)
            .flat_map(|l| l.blocks.iter())
            .filter(|b| b.size > 0)
    };
    let mut bounds: Vec<u64> = all()
        .flat_map(|b| [b.start, b.start.saturating_add(b.size)])
        .collect();
    bounds.sort_unstable();
    bounds.dedup();
    let mut spans: Vec<(u64, u64)> = all()
        .map(|b| (b.start, b.start.saturating_add(b.size)))
        .collect();
    spans.sort_unstable();
    // Prefix maximum of span ends: an interval [s, e) is covered when some span starting at or before s reaches e.
    let mut reach = Vec::with_capacity(spans.len());
    let mut m = 0u64;
    for sp in &spans {
        m = m.max(sp.1);
        reach.push(m);
    }
    let covered = |s: u64, e: u64| {
        let i = spans.partition_point(|sp| sp.0 <= s);
        i > 0 && reach[i - 1] >= e
    };
    let top = 100.0f32;
    let mut y = top;
    let mut rows = Vec::new();
    for w in bounds.windows(2) {
        let (s, e) = (w[0], w[1]);
        if covered(s, e) {
            let h = row_h(e - s);
            rows.push(Row::Covered {
                start: s,
                end: e,
                y,
                h,
            });
            y += h;
        } else {
            rows.push(Row::Gap {
                start: s,
                end: e,
                y,
            });
            y += GAP_H;
        }
    }
    let rows_end = y;
    let mut top_of: HashMap<u64, f32> = HashMap::new();
    let mut bottom_of: HashMap<u64, f32> = HashMap::new();
    for r in &rows {
        match *r {
            Row::Covered { start, end, y, h } => {
                top_of.entry(start).or_insert(y);
                bottom_of.insert(end, y + h);
            }
            Row::Gap { start, end, y } => {
                top_of.entry(start).or_insert(y);
                bottom_of.insert(end, y + GAP_H);
            }
        }
    }

    // Legend layout.
    let mut legend_rows = 0;
    if !legend.is_empty() {
        let mut x = LANES_X0;
        legend_rows = 1;
        for (label, _, _) in legend {
            let w = 26.0 + label.chars().count() as f32 * 7.0 + 18.0;
            if x + w > LANES_X1 {
                x = LANES_X0;
                legend_rows += 1;
            }
            x += w;
        }
    }
    let height = rows_end + 28.0 + legend_rows as f32 * 22.0 + 12.0;

    let mut s = String::new();
    s.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{W}\" height=\"{height}\" viewBox=\"0 0 {W} {height}\" \
         font-family=\"Helvetica Neue, Helvetica, Arial, sans-serif\">\n"
    ));
    s.push_str(&format!(
        "<rect width=\"{W}\" height=\"{height}\" fill=\"#ffffff\"/>\n"
    ));
    s.push_str(&format!(
        "<text x=\"16\" y=\"34\" font-size=\"21\" font-weight=\"700\" fill=\"#1d1d1f\">{}</text>\n",
        xml_esc(&fit(title, W - 32.0, 21.0))
    ));
    s.push_str(&format!(
        "<text x=\"16\" y=\"56\" font-size=\"13\" fill=\"#555\">{}</text>\n",
        xml_esc(&fit(subtitle, W - 32.0, 13.0))
    ));
    s.push_str(&format!(
        "<text x=\"{ADDR_X}\" y=\"88\" font-size=\"12\" font-weight=\"700\" fill=\"#333\" text-anchor=\"end\">Address</text>\n"
    ));

    // Lane geometry.
    let total_w: f32 = lanes.iter().map(|l| l.weight).sum::<f32>().max(0.001);
    let avail = LANES_X1 - LANES_X0 - GUTTER * (lanes.len().saturating_sub(1)) as f32;
    let mut lane_x = Vec::new();
    let mut x = LANES_X0;
    for l in lanes {
        let w = avail * l.weight / total_w;
        lane_x.push((x, w));
        s.push_str(&format!(
            "<text x=\"{:.1}\" y=\"88\" font-size=\"12\" font-weight=\"700\" fill=\"#333\">{}</text>\n",
            x + 2.0,
            xml_esc(&fit(&l.title, w, 12.0))
        ));
        x += w + GUTTER;
    }

    // Grid lines and address labels.
    let mut last_label = f32::MIN;
    let mono = "font-family=\"Menlo, SF Mono, DejaVu Sans Mono, monospace\"";
    let label_at = |s: &mut String, yy: f32, addr: u64, last: &mut f32| {
        if yy - *last >= 13.0 {
            s.push_str(&format!(
                "<text x=\"{ADDR_X}\" y=\"{:.1}\" font-size=\"11\" fill=\"#444\" text-anchor=\"end\" {mono}>{}</text>\n",
                yy + 4.0,
                hex(addr)
            ));
            *last = yy;
        }
    };
    for (i, r) in rows.iter().enumerate() {
        match *r {
            Row::Covered { start, end, y, h } => {
                s.push_str(&format!(
                    "<line x1=\"{:.1}\" y1=\"{y:.1}\" x2=\"{LANES_X1}\" y2=\"{y:.1}\" stroke=\"#e6e6e6\" stroke-width=\"1\"/>\n",
                    ADDR_X + 4.0
                ));
                label_at(&mut s, y, start, &mut last_label);
                let next_is_gap = matches!(rows.get(i + 1), Some(Row::Gap { .. }) | None);
                if next_is_gap {
                    label_at(&mut s, y + h, end, &mut last_label);
                }
            }
            Row::Gap { start, end, y } => {
                let mid = y + GAP_H / 2.0;
                s.push_str(&format!(
                    "<line x1=\"{LANES_X0}\" y1=\"{mid:.1}\" x2=\"{LANES_X1}\" y2=\"{mid:.1}\" stroke=\"#bbb\" stroke-dasharray=\"4 4\"/>\n"
                ));
                let txt = format!("  gap {}  ", human(end - start));
                s.push_str(&format!(
                    "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"14\" fill=\"#fff\"/>\n",
                    (LANES_X0 + LANES_X1) / 2.0 - txt.len() as f32 * 3.3,
                    mid - 7.0,
                    txt.len() as f32 * 6.6
                ));
                s.push_str(&format!(
                    "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"11\" font-style=\"italic\" fill=\"#888\" text-anchor=\"middle\">{}</text>\n",
                    (LANES_X0 + LANES_X1) / 2.0,
                    mid + 4.0,
                    xml_esc(txt.trim())
                ));
            }
        }
    }

    // Blocks.
    for (l, (lx, lw)) in lanes.iter().zip(&lane_x) {
        // Blocks at the same address range (alternate registers, aliases) share one box.
        let mut merged: Vec<(u64, u64, String, &Block)> = Vec::new();
        for b in l.blocks.iter().filter(|b| b.size > 0) {
            match merged.iter_mut().find(|m| m.0 == b.start && m.1 == b.size) {
                Some(m) => {
                    m.2.push_str(" / ");
                    m.2.push_str(&b.label);
                }
                None => merged.push((b.start, b.size, b.label.clone(), b)),
            }
        }
        // Larger first so nested/overlapping smaller blocks stay visible on top.
        merged.sort_by_key(|m| std::cmp::Reverse(m.1));
        for (start, size, label, b) in merged {
            let end = start.saturating_add(size);
            let (Some(&t), Some(&bt)) = (top_of.get(&start), bottom_of.get(&end)) else {
                continue;
            };
            let h = (bt - t - 2.0).max(4.0);
            let (x0, w) = (lx + 1.0, lw - 2.0);
            s.push_str(&format!(
                "<rect x=\"{x0:.1}\" y=\"{:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"3\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1.2\"/>\n",
                t + 1.0,
                b.fill,
                b.stroke
            ));
            let size_txt = human(size);
            let detail = if b.sub.is_empty() {
                size_txt.clone()
            } else {
                format!("{size_txt} · {}", b.sub)
            };
            if h >= 34.0 {
                s.push_str(&format!(
                    "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"13\" font-weight=\"700\" fill=\"#1d1d1f\">{}</text>\n",
                    x0 + 6.0,
                    t + 17.0,
                    xml_esc(&fit(&label, w - 10.0, 14.0))
                ));
                s.push_str(&format!(
                    "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"11\" fill=\"#333\">{}</text>\n",
                    x0 + 6.0,
                    t + 31.0,
                    xml_esc(&fit(&detail, w - 10.0, 11.0))
                ));
            } else {
                // One line: bold name then detail; tspans let the renderer place the detail after the name.
                let name = fit(&label, w * 0.6, 13.5);
                let name_w = name.chars().count() as f32 * 12.0 * 0.66;
                s.push_str(&format!(
                    "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"12\" fill=\"#1d1d1f\"><tspan font-weight=\"700\">{}</tspan><tspan dx=\"8\" font-size=\"11\" fill=\"#333\">{}</tspan></text>\n",
                    x0 + 6.0,
                    t + 1.0 + h / 2.0 + 4.0,
                    xml_esc(&name),
                    xml_esc(&fit(&detail, (w - name_w - 22.0).max(10.0), 11.0))
                ));
            }
        }
    }

    // Legend.
    if !legend.is_empty() {
        let mut lx = LANES_X0;
        let mut ly = rows_end + 26.0;
        for (label, fill, stroke) in legend {
            let w = 26.0 + label.chars().count() as f32 * 7.0 + 18.0;
            if lx + w > LANES_X1 {
                lx = LANES_X0;
                ly += 22.0;
            }
            s.push_str(&format!(
                "<rect x=\"{lx:.1}\" y=\"{:.1}\" width=\"14\" height=\"14\" rx=\"2\" fill=\"{fill}\" stroke=\"{stroke}\"/>\n",
                ly - 11.0
            ));
            s.push_str(&format!(
                "<text x=\"{:.1}\" y=\"{ly:.1}\" font-size=\"12\" fill=\"#333\">{}</text>\n",
                lx + 20.0,
                xml_esc(label)
            ));
            lx += w;
        }
    }
    s.push_str("</svg>\n");
    s
}
