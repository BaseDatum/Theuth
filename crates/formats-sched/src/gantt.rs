//! Gantt chart as SVG: WBS tree and activity table on the left, bars on a time axis on the right.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use chrono::{Datelike, Duration, NaiveDate};

use crate::cpm::Cpm;
use crate::model::{Kind, RelKind, Schedule};
use crate::mspdi::esc;

pub enum Row {
    Wbs {
        depth: usize,
        label: String,
        span: Option<(NaiveDate, NaiveDate)>,
    },
    Act {
        i: usize,
        depth: usize,
    },
}

pub struct Opts {
    pub width: u32,
    pub title: String,
    pub range: Option<(NaiveDate, NaiveDate)>,
    pub today: Option<NaiveDate>,
    pub arrows: bool,
    pub max_rows: usize,
    /// uid → "added" | "changed" | "removed": highlighted in diff images.
    pub highlight: HashMap<String, &'static str>,
}

/// Displayed dates of activity `i`: the file's dates, else the computed early dates.
pub fn span(s: &Schedule, c: &Cpm, i: usize) -> Option<(NaiveDate, NaiveDate)> {
    let a = &s.activities[i];
    let node = c.nodes.get(i).and_then(|n| n.as_ref());
    let st = a
        .start
        .map(|d| d.date())
        .or_else(|| node.and_then(|n| n.early_start))?;
    let fi = a
        .finish
        .map(|d| d.date())
        .or_else(|| node.and_then(|n| n.early_finish))
        .unwrap_or(st);
    Some((st, fi.max(st)))
}

/// Rows for the selected activities, grouped under their WBS ancestors in tree order.
pub fn rows(s: &Schedule, c: &Cpm, sel: &HashSet<usize>) -> Vec<Row> {
    let wbs_ids: HashSet<&str> = s.wbs.iter().map(|w| w.id.as_str()).collect();
    let mut kids: HashMap<Option<&str>, Vec<usize>> = HashMap::new();
    for (k, w) in s.wbs.iter().enumerate() {
        kids.entry(w.parent.as_deref().filter(|p| wbs_ids.contains(p)))
            .or_default()
            .push(k);
    }
    let mut acts: HashMap<Option<&str>, Vec<usize>> = HashMap::new();
    for &i in sel {
        let w = s.activities[i]
            .wbs
            .as_deref()
            .filter(|w| wbs_ids.contains(w));
        acts.entry(w).or_default().push(i);
    }
    for v in acts.values_mut() {
        v.sort_by(|a, b| {
            span(s, c, *a)
                .map(|x| x.0)
                .cmp(&span(s, c, *b).map(|x| x.0))
                .then(s.activities[*a].code.cmp(&s.activities[*b].code))
        });
    }
    // Which WBS nodes contain a selected activity somewhere below.
    let mut live: HashSet<&str> = HashSet::new();
    let by = s.wbs_by_id();
    for &i in sel {
        let mut cur = s.activities[i].wbs.as_deref();
        let mut guard = 0;
        while let Some(w) = cur.filter(|w| wbs_ids.contains(w)) {
            if !live.insert(w) || guard > 64 {
                break;
            }
            cur = by.get(w).and_then(|x| x.parent.as_deref());
            guard += 1;
        }
    }
    let mut out = Vec::new();
    #[allow(clippy::too_many_arguments)]
    fn walk<'a>(
        node: Option<&'a str>,
        depth: usize,
        s: &'a Schedule,
        c: &Cpm,
        kids: &HashMap<Option<&'a str>, Vec<usize>>,
        acts: &HashMap<Option<&'a str>, Vec<usize>>,
        live: &HashSet<&'a str>,
        out: &mut Vec<Row>,
    ) {
        for &i in acts.get(&node).map(|v| v.as_slice()).unwrap_or(&[]) {
            out.push(Row::Act { i, depth });
        }
        for &k in kids.get(&node).map(|v| v.as_slice()).unwrap_or(&[]) {
            let w = &s.wbs[k];
            if !live.contains(w.id.as_str()) {
                continue;
            }
            let at = out.len();
            out.push(Row::Wbs {
                depth,
                label: if w.code.is_empty() {
                    w.name.clone()
                } else {
                    format!("{}  {}", w.code, w.name)
                },
                span: None,
            });
            if depth < 40 {
                walk(Some(w.id.as_str()), depth + 1, s, c, kids, acts, live, out);
            }
            // Summary span from the activity rows below it.
            let mut lo: Option<NaiveDate> = None;
            let mut hi: Option<NaiveDate> = None;
            for r in &out[at + 1..] {
                if let Row::Act { i, .. } = r
                    && let Some((a, b)) = span(s, c, *i)
                {
                    lo = Some(lo.map_or(a, |x| x.min(a)));
                    hi = Some(hi.map_or(b, |x| x.max(b)));
                }
            }
            if let Row::Wbs { span: sp, .. } = &mut out[at] {
                *sp = lo.zip(hi);
            }
        }
    }
    walk(None, 0, s, c, &kids, &acts, &live, &mut out);
    out
}

pub fn range_of(s: &Schedule, c: &Cpm, sel: &HashSet<usize>) -> Option<(NaiveDate, NaiveDate)> {
    let mut lo: Option<NaiveDate> = None;
    let mut hi: Option<NaiveDate> = None;
    for &i in sel {
        let a = &s.activities[i];
        let mut ds: Vec<NaiveDate> = Vec::new();
        if let Some((x, y)) = span(s, c, i) {
            ds.push(x);
            ds.push(y);
        }
        ds.extend(a.baseline_start.map(|d| d.date()));
        ds.extend(a.baseline_finish.map(|d| d.date()));
        for d in ds {
            lo = Some(lo.map_or(d, |x| x.min(d)));
            hi = Some(hi.map_or(d, |x| x.max(d)));
        }
    }
    lo.zip(hi)
}

fn trunc(s: &str, px: f64, char_px: f64) -> String {
    let max = (px / char_px).floor() as usize;
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let t: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{t}…")
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn svg(s: &Schedule, c: &Cpm, all_rows: &[Row], o: &Opts) -> String {
    let w = o.width.max(900) as f64;
    let truncated = all_rows.len() > o.max_rows;
    let rows = &all_rows[..all_rows.len().min(o.max_rows)];
    let row_h = 20.0;
    let header = 70.0;
    let legend = 34.0;
    let n_rows = rows.len() + usize::from(truncated);
    let h = header + row_h * n_rows.max(1) as f64 + legend;
    let left = (w * 0.40).clamp(520.0, 720.0);
    let x0 = left + 10.0;
    let x1 = w - 24.0;
    let sel: HashSet<usize> = rows
        .iter()
        .filter_map(|r| {
            if let Row::Act { i, .. } = r {
                Some(*i)
            } else {
                None
            }
        })
        .collect();
    let (mut d0, mut d1) = o.range.or_else(|| range_of(s, c, &sel)).unwrap_or_else(|| {
        let t = chrono::Local::now().date_naive();
        (t, t + Duration::days(30))
    });
    let span_days = (d1 - d0).num_days().max(1);
    let pad = (span_days / 30).max(2);
    d0 -= Duration::days(pad);
    d1 += Duration::days(pad);
    let days = (d1 - d0).num_days().max(1) as f64;
    // Clamped to the chart so bars outside a window stop at its edge.
    let px = |d: NaiveDate| (x0 + (x1 - x0) * ((d - d0).num_days() as f64) / days).clamp(x0, x1);
    let px_end = |d: NaiveDate| px(d + Duration::days(1));

    let mut o_ = String::new();
    let _ = writeln!(
        o_,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="Helvetica, Arial, sans-serif"><defs><marker id="ah" viewBox="0 0 6 6" refX="5" refY="3" markerWidth="5" markerHeight="5" orient="auto"><path d="M0,0 L6,3 L0,6 z" fill="#6b7785"/></marker></defs><rect width="100%" height="100%" fill="#ffffff"/>"##
    );
    let _ = writeln!(
        o_,
        r##"<text x="12" y="20" font-size="15" font-weight="bold" fill="#1f2933">{}</text>"##,
        esc(&o.title)
    );
    // Header columns.
    let cols = [
        (10.0, "ID"),
        (100.0, "Activity"),
        (left - 222.0, "Dur"),
        (left - 180.0, "Start"),
        (left - 95.0, "Finish"),
    ];
    for (x, t) in cols {
        let _ = writeln!(
            o_,
            r##"<text x="{x}" y="{}" font-size="11" font-weight="bold" fill="#52606d">{t}</text>"##,
            header - 8.0
        );
    }
    let _ = writeln!(
        o_,
        r##"<rect x="0" y="{}" width="{w}" height="1" fill="#9aa5b1"/>"##,
        header - 1.0
    );
    // Time axis: choose tiers by span.
    type Ticks = Vec<(NaiveDate, String)>;
    let (upper, lower): (Ticks, Ticks) = {
        let mut up = Vec::new();
        let mut lo = Vec::new();
        let first_month = NaiveDate::from_ymd_opt(d0.year(), d0.month(), 1).unwrap_or(d0);
        let next_month = |d: NaiveDate| {
            if d.month() == 12 {
                NaiveDate::from_ymd_opt(d.year() + 1, 1, 1)
            } else {
                NaiveDate::from_ymd_opt(d.year(), d.month() + 1, 1)
            }
        };
        if days <= 70.0 {
            let mut d = first_month;
            while d <= d1 {
                up.push((d, format!("{} {}", MONTHS[d.month0() as usize], d.year())));
                d = next_month(d).unwrap_or(d1 + Duration::days(1));
            }
            let mut d = d0 - Duration::days(d0.weekday().num_days_from_monday() as i64);
            while d <= d1 {
                lo.push((d, format!("{}", d.day())));
                d += Duration::days(7);
            }
        } else if days <= 900.0 {
            let mut d = NaiveDate::from_ymd_opt(d0.year(), 1, 1).unwrap_or(d0);
            while d <= d1 {
                up.push((d, d.year().to_string()));
                d = NaiveDate::from_ymd_opt(d.year() + 1, 1, 1).unwrap_or(d1 + Duration::days(1));
            }
            let mut d = first_month;
            let step = if days > 500.0 { 2 } else { 1 };
            while d <= d1 {
                lo.push((d, MONTHS[d.month0() as usize].to_string()));
                for _ in 0..step {
                    d = next_month(d).unwrap_or(d1 + Duration::days(1));
                }
            }
        } else {
            let step = ((days / 365.0) / 14.0).ceil().max(1.0) as i32;
            let mut d = NaiveDate::from_ymd_opt(d0.year(), 1, 1).unwrap_or(d0);
            while d <= d1 {
                lo.push((d, d.year().to_string()));
                d = NaiveDate::from_ymd_opt(d.year() + step, 1, 1)
                    .unwrap_or(d1 + Duration::days(1));
            }
        }
        (up, lo)
    };
    let body_top = header;
    let body_bot = header + row_h * n_rows.max(1) as f64;
    for (d, t) in &upper {
        let x = px(*d);
        if x > x0 {
            let _ = writeln!(
                o_,
                r##"<line x1="{x:.1}" y1="26" x2="{x:.1}" y2="{body_bot}" stroke="#cbd2d9" stroke-width="1"/>"##
            );
        }
        let _ = writeln!(
            o_,
            r##"<text x="{:.1}" y="38" font-size="11" font-weight="bold" fill="#323f4b">{}</text>"##,
            x.max(x0) + 3.0,
            esc(t)
        );
    }
    for (d, t) in &lower {
        if *d < d0 {
            continue;
        }
        let x = px(*d);
        let _ = writeln!(
            o_,
            r##"<line x1="{x:.1}" y1="44" x2="{x:.1}" y2="{body_bot}" stroke="#eef1f4" stroke-width="1"/><text x="{:.1}" y="{}" font-size="10" fill="#52606d">{}</text>"##,
            x + 2.0,
            header - 8.0,
            esc(t)
        );
    }
    let _ = writeln!(
        o_,
        r##"<line x1="{left}" y1="26" x2="{left}" y2="{body_bot}" stroke="#9aa5b1" stroke-width="1"/>"##
    );

    let idx_row: HashMap<usize, usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(r, row)| {
            if let Row::Act { i, .. } = row {
                Some((*i, r))
            } else {
                None
            }
        })
        .collect();
    let fmt = |d: NaiveDate| d.format("%d-%b-%y").to_string();
    let mut bar_pos: HashMap<usize, (f64, f64, f64)> = HashMap::new(); // i -> (x_start, x_end, y_mid)
    for (r, row) in rows.iter().enumerate() {
        let y = body_top + row_h * r as f64;
        match row {
            Row::Wbs { depth, label, span } => {
                let _ = writeln!(
                    o_,
                    r##"<rect x="0" y="{y}" width="{w}" height="{row_h}" fill="#1f4e8c" fill-opacity="0.08"/>"##
                );
                let tx = 10.0 + 12.0 * *depth as f64;
                let _ = writeln!(
                    o_,
                    r##"<text x="{tx}" y="{:.1}" font-size="11" font-weight="bold" fill="#1f2933">{}</text>"##,
                    y + 14.0,
                    esc(&trunc(label, left - 240.0 - tx, 6.4))
                );
                if let Some((a, b)) = span {
                    let _ = writeln!(
                        o_,
                        r##"<text x="{}" y="{:.1}" font-size="10" fill="#323f4b">{}</text><text x="{}" y="{:.1}" font-size="10" fill="#323f4b">{}</text>"##,
                        left - 180.0,
                        y + 14.0,
                        fmt(*a),
                        left - 95.0,
                        y + 14.0,
                        fmt(*b)
                    );
                    let (xa, xb) = (px(*a), px_end(*b));
                    let _ = writeln!(
                        o_,
                        r##"<path d="M{xa:.1},{:.1} H{xb:.1} V{:.1} L{:.1},{:.1} L{:.1},{:.1} L{:.1},{:.1} L{xa:.1},{:.1} z" fill="#1f2933"/>"##,
                        y + 6.0,
                        y + 14.0,
                        xb - 4.0,
                        y + 10.0,
                        xa + 4.0,
                        y + 10.0,
                        xa + 4.0,
                        y + 10.0,
                        y + 14.0
                    );
                }
            }
            Row::Act { i, depth } => {
                let a = &s.activities[*i];
                if r % 2 == 1 {
                    let _ = writeln!(
                        o_,
                        r##"<rect x="0" y="{y}" width="{w}" height="{row_h}" fill="#000000" fill-opacity="0.025"/>"##
                    );
                }
                let crit = c.is_critical(*i);
                let hl = o.highlight.get(&a.uid).copied();
                let name_color = match hl {
                    Some("added") => "#1e8e3e",
                    Some("changed") => "#c25e00",
                    Some("removed") => "#c0392b",
                    _ => "#1f2933",
                };
                let tx = 100.0 + 12.0 * *depth as f64;
                let _ = writeln!(
                    o_,
                    r##"<text x="10" y="{:.1}" font-size="10.5" fill="#52606d">{}</text>"##,
                    y + 14.0,
                    esc(&trunc(&a.code, 86.0, 6.0))
                );
                let mark = match hl {
                    Some("added") => "+ ",
                    Some("changed") => "Δ ",
                    Some("removed") => "− ",
                    _ => "",
                };
                let _ = writeln!(
                    o_,
                    r##"<text x="{tx}" y="{:.1}" font-size="11" fill="{name_color}">{}{}</text>"##,
                    y + 14.0,
                    mark,
                    esc(&trunc(&a.name, left - 232.0 - tx, 6.2))
                );
                let _ = writeln!(
                    o_,
                    r##"<text x="{}" y="{:.1}" font-size="10" fill="#323f4b" text-anchor="end">{}d</text>"##,
                    left - 190.0,
                    y + 14.0,
                    (a.duration * 10.0).round() / 10.0
                );
                let Some((st, fi)) = span(s, c, *i) else {
                    continue;
                };
                let _ = writeln!(
                    o_,
                    r##"<text x="{}" y="{:.1}" font-size="10" fill="#323f4b">{}</text><text x="{}" y="{:.1}" font-size="10" fill="#323f4b">{}</text>"##,
                    left - 180.0,
                    y + 14.0,
                    fmt(st),
                    left - 95.0,
                    y + 14.0,
                    fmt(fi)
                );
                let (xa, xb) = (px(st), px_end(fi));
                let ym = y + row_h / 2.0;
                if let (Some(bs), Some(bf)) = (a.baseline_start, a.baseline_finish) {
                    let (ba, bb) = (px(bs.date()), px_end(bf.date().max(bs.date())));
                    let _ = writeln!(
                        o_,
                        r##"<rect x="{ba:.1}" y="{:.1}" width="{:.1}" height="3" fill="#9aa5b1"/>"##,
                        y + 15.5,
                        (bb - ba).max(1.5)
                    );
                }
                let color = if crit {
                    "#d64541"
                } else if a.kind == Kind::Loe {
                    "#8e7cc3"
                } else {
                    "#3b7dd8"
                };
                let dark = if crit { "#8f1d17" } else { "#1d4f91" };
                if a.is_milestone() || (a.duration == 0.0 && st == fi) {
                    let cx = if a.is_milestone() { xa } else { xb };
                    let _ = writeln!(
                        o_,
                        r##"<path d="M{cx:.1},{:.1} l6,6 l-6,6 l-6,-6 z" fill="{}" stroke="#1f2933" stroke-width="0.6"/>"##,
                        ym - 6.0,
                        if crit { "#d64541" } else { "#1f2933" }
                    );
                    bar_pos.insert(*i, (cx, cx, ym));
                } else {
                    let bw = (xb - xa).max(2.0);
                    let _ = writeln!(
                        o_,
                        r##"<rect x="{xa:.1}" y="{:.1}" width="{bw:.1}" height="10" rx="2" fill="{color}"/>"##,
                        y + 4.0
                    );
                    if a.pct > 0.0 {
                        let pw = bw * (a.pct.min(100.0) / 100.0);
                        let _ = writeln!(
                            o_,
                            r##"<rect x="{xa:.1}" y="{:.1}" width="{pw:.1}" height="4" fill="{dark}"/>"##,
                            y + 7.0
                        );
                    }
                    bar_pos.insert(*i, (xa, xa + bw, ym));
                }
            }
        }
    }
    if o.arrows {
        let idx = s.activity_index();
        for r in &s.relations {
            let (Some(&p), Some(&q)) = (idx.get(r.pred.as_str()), idx.get(r.succ.as_str())) else {
                continue;
            };
            let (Some(&(ps, pe, py)), Some(&(qs, qe, qy))) = (bar_pos.get(&p), bar_pos.get(&q))
            else {
                continue;
            };
            if !idx_row.contains_key(&p) || !idx_row.contains_key(&q) {
                continue;
            }
            let (fx, tx) = match r.kind {
                RelKind::Fs => (pe, qs),
                RelKind::Ss => (ps, qs),
                RelKind::Ff => (pe, qe),
                RelKind::Sf => (ps, qe),
            };
            let into_end = matches!(r.kind, RelKind::Ff | RelKind::Sf);
            let ty = if qy > py { qy - 6.0 } else { qy + 6.0 };
            let elbow = fx + 5.0;
            let path = if !into_end && tx >= elbow {
                format!("M{fx:.1},{py:.1} H{tx:.1} V{ty:.1}")
            } else {
                let tx2 = if into_end { tx + 5.0 } else { tx - 5.0 };
                format!(
                    "M{fx:.1},{py:.1} H{elbow:.1} V{:.1} H{tx2:.1} V{ty:.1}",
                    (py + qy) / 2.0
                )
            };
            let crit = c.is_critical(p) && c.is_critical(q);
            let _ = writeln!(
                o_,
                r##"<path d="{path}" fill="none" stroke="{}" stroke-width="0.9" marker-end="url(#ah)"/>"##,
                if crit { "#e08a84" } else { "#8996a3" }
            );
        }
    }
    let mut vline = |d: NaiveDate, color: &str, label: &str, dash: &str| {
        if d < d0 || d > d1 {
            return;
        }
        let x = px(d);
        let _ = writeln!(
            o_,
            r##"<line x1="{x:.1}" y1="{}" x2="{x:.1}" y2="{body_bot}" stroke="{color}" stroke-width="1.4" stroke-dasharray="{dash}"/><text x="{:.1}" y="{}" font-size="9.5" fill="{color}">{label}</text>"##,
            header - 24.0,
            x + 2.0,
            header - 22.0
        );
    };
    if let Some(dd) = c.data_date {
        vline(dd, "#2f6fb0", "data date", "4,3");
    }
    if let Some(t) = o.today {
        vline(t, "#e67e22", "today", "");
    }
    if truncated {
        let y = body_top + row_h * rows.len() as f64;
        let _ = writeln!(
            o_,
            r##"<text x="10" y="{:.1}" font-size="11" font-style="italic" fill="#7b8794">… {} more rows not shown (filter by wbs / window or raise max_rows)</text>"##,
            y + 14.0,
            all_rows.len() - rows.len()
        );
    }
    // Legend.
    let ly = body_bot + 12.0;
    let _ = writeln!(
        o_,
        r##"<rect x="0" y="{body_bot}" width="{w}" height="1" fill="#9aa5b1"/>"##
    );
    let items: [(&str, &str); 6] = [
        (
            r##"<rect x="0" y="0" width="26" height="10" rx="2" fill="#d64541"/>"##,
            "critical",
        ),
        (
            r##"<rect x="0" y="0" width="26" height="10" rx="2" fill="#3b7dd8"/><rect x="0" y="3" width="13" height="4" fill="#1d4f91"/>"##,
            "non-critical (dark = % complete)",
        ),
        (
            r##"<rect x="0" y="6" width="26" height="3" fill="#9aa5b1"/>"##,
            "baseline",
        ),
        (
            r##"<path d="M6,-1 l6,6 l-6,6 l-6,-6 z" fill="#1f2933"/>"##,
            "milestone",
        ),
        (
            r##"<path d="M0,1 H26 V9 L22,5 L4,5 L0,9 z" fill="#1f2933"/>"##,
            "WBS summary",
        ),
        (
            r##"<line x1="12" y1="-2" x2="12" y2="12" stroke="#e67e22" stroke-width="1.6"/>"##,
            "today",
        ),
    ];
    let mut lx = 12.0;
    for (shape, label) in items {
        let _ = writeln!(
            o_,
            r##"<g transform="translate({lx},{ly})">{shape}<text x="32" y="9.5" font-size="10.5" fill="#323f4b">{label}</text></g>"##
        );
        lx += 42.0 + label.len() as f64 * 6.0;
    }
    o_.push_str("</svg>\n");
    o_
}
