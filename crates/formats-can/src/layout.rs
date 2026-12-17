//! Message bit-layout view (like the Vector CANdb++ layout tab): one row per payload byte, bit 7 on the left,
//! each signal a coloured run of cells with its name, MSB/LSB markers and a legend with scaling.

use std::fmt::Write as _;

use crate::db::{bit_positions, msb_lsb, sig_notation, Msg, Mux, Sig};
use crate::{fnum, xml_esc};

const PALETTE: [&str; 12] = [
    "#8DB6E2", "#F7B77A", "#9ED39A", "#F29C9B", "#A8DAD6", "#CDB0D6", "#F4DD86", "#C9AC97",
    "#FFC3CB", "#BFC4CC", "#B9D98C", "#E6B3E0",
];
const FONT: &str = "font-family=\"-apple-system, 'Segoe UI', Helvetica, Arial, sans-serif\"";

/// Signals shown for a mux selection: plain and switch signals always, multiplexed ones only for `mux`.
pub(crate) fn signals_for_mux(m: &Msg, mux: Option<u64>) -> Vec<&Sig> {
    m.signals
        .iter()
        .filter(|s| match (s.mux.mux_value(), mux) {
            (None, _) => true,
            (Some(v), Some(w)) => v == w,
            (Some(_), None) => true,
        })
        .collect()
}

/// Distinct multiplexer values used by a message's multiplexed signals.
pub(crate) fn mux_values(m: &Msg) -> Vec<u64> {
    let mut v: Vec<u64> = m.signals.iter().filter_map(|s| s.mux.mux_value()).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// SVG of the layout. `highlight` names signals drawn with a thick red outline (diffs).
pub(crate) fn layout_svg(
    m: &Msg,
    mux: Option<u64>,
    title_suffix: &str,
    highlight: &[String],
) -> String {
    let sigs = signals_for_mux(m, mux);
    let bytes = (m.size.max(1) as usize).min(64);
    let cw = 104.0;
    let ch = if bytes > 16 { 26.0 } else { 40.0 };
    let left = 72.0;
    let top = 92.0;
    let grid_w = cw * 8.0;
    let grid_h = ch * bytes as f64;
    let legend_row = 22.0;
    let legend_top = top + grid_h + 40.0;
    let width = left + grid_w + 40.0;
    let height = legend_top + 28.0 + legend_row * sigs.len() as f64 + 24.0;

    // Cell → signals covering it.
    let mut cells: Vec<Vec<usize>> = vec![Vec::new(); bytes * 8];
    let mut outside: Vec<usize> = Vec::new();
    for (i, s) in sigs.iter().enumerate() {
        match bit_positions(s, bytes) {
            Some(ps) => {
                for p in ps {
                    cells[p as usize].push(i);
                }
            }
            None => outside.push(i),
        }
    }
    let cell_xy = |p: usize| {
        let (byte, bit) = (p / 8, p % 8);
        (left + (7 - bit) as f64 * cw, top + byte as f64 * ch)
    };

    let mut o = String::with_capacity(32 * 1024);
    let _ = write!(
        o,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" {FONT}>\
<rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>"
    );
    let mut title = format!(
        "{} {} · {} byte{}",
        m.id_hex(),
        m.name,
        m.size,
        if m.size == 1 { "" } else { "s" }
    );
    if let Some(s) = &m.sender {
        let _ = write!(title, " · sender {s}");
    }
    let _ = write!(
        o,
        "<text x=\"{left}\" y=\"34\" font-size=\"20\" font-weight=\"600\" fill=\"#1F2328\">{}</text>",
        xml_esc(&title)
    );
    let mut sub = String::new();
    if let Some(v) = mux {
        let _ = write!(sub, "multiplexer value {v} · ");
    }
    let _ = write!(sub, "{} signals", sigs.len());
    if let Some(c) = m.cycle_ms().filter(|c| *c > 0.0) {
        let _ = write!(sub, " · cycle {} ms", fnum(c));
    }
    sub.push_str(title_suffix);
    let _ = write!(
        o,
        "<text x=\"{left}\" y=\"56\" font-size=\"13\" fill=\"#57606A\">{}</text>",
        xml_esc(&sub)
    );
    // Column headers (bit numbers) and row headers (byte numbers).
    for bit in 0..8 {
        let x = left + (7 - bit) as f64 * cw + cw / 2.0;
        let _ = write!(o, "<text x=\"{x}\" y=\"{}\" font-size=\"12\" fill=\"#57606A\" text-anchor=\"middle\">bit {bit}</text>", top - 10.0);
    }
    for b in 0..bytes {
        let y = top + b as f64 * ch + ch / 2.0 + 4.0;
        let _ = write!(o, "<text x=\"{}\" y=\"{y}\" font-size=\"12\" fill=\"#57606A\" text-anchor=\"end\">byte {b}</text>", left - 10.0);
    }
    // Cells.
    for (p, covering) in cells.iter().enumerate() {
        let (x, y) = cell_xy(p);
        if covering.is_empty() {
            let _ = write!(
                o,
                "<rect x=\"{x}\" y=\"{y}\" width=\"{cw}\" height=\"{ch}\" fill=\"#F6F8FA\"/>"
            );
        } else {
            let band = ch / covering.len() as f64;
            for (k, &i) in covering.iter().enumerate() {
                let _ = write!(
                    o,
                    "<rect x=\"{x}\" y=\"{:.2}\" width=\"{cw}\" height=\"{band:.2}\" fill=\"{}\"/>",
                    y + k as f64 * band,
                    PALETTE[i % PALETTE.len()]
                );
            }
            if covering.len() > 1 {
                let _ = write!(
                    o,
                    "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"none\" stroke=\"#CF222E\" stroke-width=\"2\" stroke-dasharray=\"4 3\"/>",
                    x + 2.0,
                    y + 2.0,
                    cw - 4.0,
                    ch - 4.0
                );
            }
        }
        let _ = write!(
            o,
            "<text x=\"{}\" y=\"{}\" font-size=\"9\" fill=\"#8C959F\" text-anchor=\"end\">{p}</text>",
            x + cw - 4.0,
            y + 11.0
        );
    }
    // Signal borders, labels, MSB/LSB markers.
    for (i, s) in sigs.iter().enumerate() {
        let Some(ps) = bit_positions(s, bytes) else {
            continue;
        };
        let hl = highlight.contains(&s.name);
        // Runs per byte row: contiguous columns.
        let mut by_row: std::collections::BTreeMap<u64, Vec<u64>> = Default::default();
        for p in &ps {
            by_row.entry(p / 8).or_default().push(p % 8);
        }
        let mut best: Option<(f64, f64, f64)> = None; // (x, y, width) of the longest run
        for (row, bits) in &by_row {
            let hi = *bits.iter().max().unwrap_or(&0);
            let lo = *bits.iter().min().unwrap_or(&0);
            let x = left + (7 - hi) as f64 * cw;
            let w = (hi - lo + 1) as f64 * cw;
            let y = top + *row as f64 * ch;
            let (stroke, sw) = if hl {
                ("#CF222E", 3.5)
            } else {
                ("#24292F", 1.6)
            };
            let _ = write!(
                o,
                "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{ch}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>"
            );
            if best.is_none_or(|(_, _, bw)| w > bw) {
                best = Some((x, y, w));
            }
        }
        if let Some((x, y, w)) = best {
            let max_chars = ((w - 12.0) / 8.0).max(1.0) as usize;
            let label = format!(
                "{}{}",
                i + 1,
                if max_chars > 3 {
                    format!(" {}", s.name)
                } else {
                    String::new()
                }
            );
            let label = ellipsize(&label, max_chars);
            let fs = if ch < 30.0 { 11 } else { 13 };
            let _ = write!(
                o,
                "<text x=\"{}\" y=\"{}\" font-size=\"{fs}\" font-weight=\"600\" fill=\"#1F2328\" text-anchor=\"middle\">{}</text>",
                x + w / 2.0,
                y + ch / 2.0 + if ch < 30.0 { 5.0 } else { 3.0 },
                xml_esc(&label)
            );
        }
        if let Some((msb, lsb)) = msb_lsb(s, bytes) {
            for (p, tag) in [(msb, "MSB"), (lsb, "LSB")] {
                if s.size == 1 && tag == "LSB" {
                    continue;
                }
                let (x, y) = cell_xy(p as usize);
                let _ = write!(
                    o,
                    "<text x=\"{}\" y=\"{}\" font-size=\"9\" font-weight=\"700\" fill=\"#0550AE\">{tag}</text>",
                    x + 4.0,
                    y + ch - 5.0
                );
            }
        }
    }
    // Legend.
    let _ = write!(
        o,
        "<text x=\"{left}\" y=\"{}\" font-size=\"12\" font-weight=\"600\" fill=\"#57606A\">#  signal</text>\
<text x=\"{}\" y=\"{}\" font-size=\"12\" font-weight=\"600\" fill=\"#57606A\">layout</text>\
<text x=\"{}\" y=\"{}\" font-size=\"12\" font-weight=\"600\" fill=\"#57606A\">factor, offset  [min | max]  unit</text>\
<text x=\"{}\" y=\"{}\" font-size=\"12\" font-weight=\"600\" fill=\"#57606A\">mux</text>",
        legend_top,
        left + 360.0,
        legend_top,
        left + 480.0,
        legend_top,
        left + grid_w - 30.0,
        legend_top
    );
    for (i, s) in sigs.iter().enumerate() {
        let y = legend_top + 22.0 + i as f64 * legend_row;
        let hl = highlight.contains(&s.name);
        let _ = write!(
            o,
            "<rect x=\"{}\" y=\"{}\" width=\"14\" height=\"14\" rx=\"2\" fill=\"{}\" stroke=\"{}\"/>",
            left - 22.0,
            y - 11.0,
            PALETTE[i % PALETTE.len()],
            if hl { "#CF222E" } else { "#24292F" }
        );
        let warn = if outside.contains(&i) {
            "  ⚠ outside payload"
        } else {
            ""
        };
        let weight = if hl { "700" } else { "400" };
        let color = if hl { "#CF222E" } else { "#1F2328" };
        let _ = write!(
            o,
            "<text x=\"{left}\" y=\"{y}\" font-size=\"13\" font-weight=\"{weight}\" fill=\"{color}\">{}  {}{}</text>\
<text x=\"{}\" y=\"{y}\" font-size=\"13\" fill=\"#1F2328\" font-family=\"Menlo, Consolas, monospace\">{}</text>\
<text x=\"{}\" y=\"{y}\" font-size=\"13\" fill=\"#1F2328\">{}</text>\
<text x=\"{}\" y=\"{y}\" font-size=\"13\" fill=\"#1F2328\">{}</text>",
            i + 1,
            xml_esc(&ellipsize(&s.name, 44)),
            warn,
            left + 360.0,
            xml_esc(&sig_notation(s)),
            left + 480.0,
            xml_esc(&format!(
                "{}, {}  [{} | {}]  {}",
                fnum(s.factor),
                fnum(s.offset),
                fnum(s.min),
                fnum(s.max),
                s.unit
            )),
            left + grid_w - 30.0,
            match s.mux {
                Mux::Plain => String::new(),
                ref m => m.label(),
            }
        );
    }
    o.push_str("</svg>");
    o
}

fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}
