//! Proportional & flow diagrams: Treemap, Sankey, Venn.
//! Lane: `session-surface-diagrams-charts`.
//! React source: `crates/desktop/ui/src/components/chat/surface/diagrams/{Treemap,Sankey,Venn}.tsx`.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::f32::consts::PI;

use rune::{Cursor, Cx, El, LineCap, Path, Shape, Tx, col, el, text};
use serde::Deserialize;

use crate::app::State;
use crate::session::surface::parse::{json_value_hash, str_hash};

use super::{
    AXIS_LH, DiagramPalette, LABEL_LH, Rect, UnitState, axis_mono_style, axis_style,
    center_label_el, chart_container, circle_path, empty_diagram, label_medium_style,
    label_mono_style, left_label_el, masked_label_el, num, paint_of, plot_stage, right_label_el,
    selected_unit, toggle_unit, truncate_chars, unit_paint, with_unit,
};

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    let dark = cx.system_dark();
    let props_hash = json_value_hash(props);
    let sel_hash = selected_unit(s, key).map(str_hash);
    rune::memo(
        format!("{key}/memo"),
        (kind, props_hash, dark, sel_hash),
        || {
            let pal = DiagramPalette::from_cx(cx);
            let inner = match kind {
                "Treemap" => render_treemap(s, props, key, &pal),
                "Sankey" => render_sankey(s, props, key, &pal),
                "Venn" => render_venn(s, props, key, &pal),
                other => empty_diagram(key, None, &format!("Unknown flow/area diagram: {other}"), &pal),
            };
            col().w_full().min_w(0.0).child(inner)
        },
    )
}

// ===========================================================================
// 1. Treemap (Bruls/Huizing/van Wijk squarified layout + grouped headers)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TreemapProps {
    title: Option<String>,
    items: Vec<TreemapItem>,
    unit: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
struct TreemapItem {
    id: Option<String>,
    label: String,
    value: f64,
    group: Option<String>,
    state: Option<String>,
}

struct SquarifyInput {
    idx: usize,
    weight: f64,
}

struct SquarifyRect {
    idx: usize,
    rect: Rect,
}

/// Bruls, Huizing & van Wijk squarified treemap layout.
fn squarify(mut items: Vec<SquarifyInput>, bounds: Rect) -> Vec<SquarifyRect> {
    items.retain(|it| it.weight.is_finite() && it.weight > 0.0);
    if items.is_empty() || bounds.w <= 0.0 || bounds.h <= 0.0 {
        return Vec::new();
    }
    items.sort_by(|a, b| b.weight.total_cmp(&a.weight));

    let total: f64 = items.iter().map(|i| i.weight).sum();
    if total <= 0.0 {
        return Vec::new();
    }

    let area_scale = ((bounds.w as f64) * (bounds.h as f64)) / total;
    let scaled: Vec<(usize, f64)> = items.iter().map(|i| (i.idx, i.weight * area_scale)).collect();

    let mut out = Vec::with_capacity(scaled.len());
    let mut rem = bounds;
    let mut cursor = 0;

    while cursor < scaled.len() {
        let short_side = (rem.w.min(rem.h) as f64).max(1.0);
        let mut row: Vec<(usize, f64)> = vec![scaled[cursor]];
        let mut row_sum = scaled[cursor].1;
        cursor += 1;

        while cursor < scaled.len() {
            let next = scaled[cursor];
            let cur_worst = worst_aspect(&row, row_sum, short_side);
            let mut cand_row = row.clone();
            cand_row.push(next);
            let cand_worst = worst_aspect(&cand_row, row_sum + next.1, short_side);
            if cand_worst <= cur_worst {
                row.push(next);
                row_sum += next.1;
                cursor += 1;
            } else {
                break;
            }
        }

        // Lay out this row along the shorter side of `rem`.
        if rem.w >= rem.h {
            let strip_w = ((row_sum / (rem.h as f64).max(1.0)) as f32).min(rem.w);
            let mut y = rem.y;
            for (idx, area) in &row {
                let h = ((area / (strip_w as f64).max(1.0)) as f32).min(rem.bottom() - y);
                out.push(SquarifyRect {
                    idx: *idx,
                    rect: Rect {
                        x: rem.x,
                        y,
                        w: strip_w,
                        h: h.max(0.0),
                    },
                });
                y += h;
            }
            rem.x += strip_w;
            rem.w = (rem.w - strip_w).max(0.0);
        } else {
            let strip_h = ((row_sum / (rem.w as f64).max(1.0)) as f32).min(rem.h);
            let mut x = rem.x;
            for (idx, area) in &row {
                let w = ((area / (strip_h as f64).max(1.0)) as f32).min(rem.right() - x);
                out.push(SquarifyRect {
                    idx: *idx,
                    rect: Rect {
                        x,
                        y: rem.y,
                        w: w.max(0.0),
                        h: strip_h,
                    },
                });
                x += w;
            }
            rem.y += strip_h;
            rem.h = (rem.h - strip_h).max(0.0);
        }
    }

    out
}

fn worst_aspect(row: &[(usize, f64)], sum: f64, side: f64) -> f64 {
    if row.is_empty() || sum <= 0.0 || side <= 0.0 {
        return f64::INFINITY;
    }
    let mut r_min = f64::INFINITY;
    let mut r_max = 0.0_f64;
    for &(_, a) in row {
        r_min = r_min.min(a);
        r_max = r_max.max(a);
    }
    let s2 = side * side;
    let sum2 = sum * sum;
    ((s2 * r_max) / sum2).max(sum2 / (s2 * r_min.max(1e-9)))
}

fn render_treemap(
    s: &State,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: TreemapProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    let valid: Vec<(usize, &TreemapItem)> = props
        .items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.value.is_finite() && it.value > 0.0)
        .collect();

    if valid.is_empty() {
        return empty_diagram(key, props.title.as_deref(), "No treemap items", pal);
    }

    let total: f64 = valid.iter().map(|(_, it)| it.value).sum();
    let unit = props.unit.as_deref();
    let sel = selected_unit(s, key);

    let stage_w = 560.0_f32;
    let stage_h = 320.0_f32;
    let outer = Rect {
        x: 2.0,
        y: 2.0,
        w: stage_w - 4.0,
        h: stage_h - 4.0,
    };

    // Group items preserving appearance order.
    let mut group_names: Vec<String> = Vec::new();
    let mut group_map: HashMap<String, Vec<(usize, &TreemapItem)>> = HashMap::new();
    for &(idx, item) in &valid {
        let g = item.group.clone().unwrap_or_default();
        if !group_map.contains_key(&g) {
            group_names.push(g.clone());
        }
        group_map.entry(g).or_default().push((idx, item));
    }

    let has_named_groups = group_names.len() > 1
        || (group_names.len() == 1 && !group_names[0].trim().is_empty());

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    if has_named_groups {
        let group_inputs: Vec<SquarifyInput> = group_names
            .iter()
            .enumerate()
            .map(|(gi, g)| SquarifyInput {
                idx: gi,
                weight: group_map[g].iter().map(|(_, it)| it.value).sum(),
            })
            .collect();
        let group_rects = squarify(group_inputs, outer);
        const HEADER_H: f32 = 20.0;

        for gr in group_rects {
            let gi = gr.idx;
            let gname = &group_names[gi];
            let g_color = pal.series_color(gi);
            let box_r = Rect {
                x: gr.rect.x + 2.0,
                y: gr.rect.y + 2.0,
                w: (gr.rect.w - 4.0).max(0.0),
                h: (gr.rect.h - 4.0).max(0.0),
            };
            if box_r.w < 4.0 || box_r.h < 4.0 {
                continue;
            }

            shape = shape.rounded_rect(
                [box_r.x, box_r.y, box_r.w, box_r.h],
                4.0,
                g_color.alpha(0.08),
            );
            let border_p = Path::new()
                .move_to([box_r.x, box_r.y])
                .line_to([box_r.right(), box_r.y])
                .line_to([box_r.right(), box_r.bottom()])
                .line_to([box_r.x, box_r.bottom()])
                .close();
            shape = shape.stroke_path(&border_p, 1.0, LineCap::Butt, g_color.alpha(0.45));

            let show_header = box_r.w >= 54.0 && box_r.h >= 34.0 && !gname.trim().is_empty();
            if show_header {
                overlays.push(left_label_el(
                    format!("{key}/tmgh/{gi}"),
                    box_r.x + 6.0,
                    box_r.y + HEADER_H * 0.5,
                    (box_r.w - 10.0).max(16.0),
                    gname.clone(),
                    axis_style(),
                    pal.text_muted,
                ));
            }

            let inner = Rect {
                x: box_r.x + 3.0,
                y: box_r.y + if show_header { HEADER_H } else { 3.0 },
                w: (box_r.w - 6.0).max(0.0),
                h: (box_r.h - if show_header { HEADER_H + 3.0 } else { 6.0 }).max(0.0),
            };
            let members = &group_map[gname];
            let inputs: Vec<SquarifyInput> = members
                .iter()
                .enumerate()
                .map(|(mi, (_, it))| SquarifyInput {
                    idx: mi,
                    weight: it.value,
                })
                .collect();
            for cell in squarify(inputs, inner) {
                let (orig_idx, item) = members[cell.idx];
                draw_treemap_cell(
                    key,
                    orig_idx,
                    item,
                    gi,
                    cell.rect,
                    total,
                    unit,
                    sel,
                    pal,
                    &mut shape,
                    &mut overlays,
                );
            }
        }
    } else {
        let inputs: Vec<SquarifyInput> = valid
            .iter()
            .enumerate()
            .map(|(vi, (_, it))| SquarifyInput {
                idx: vi,
                weight: it.value,
            })
            .collect();
        for cell in squarify(inputs, outer) {
            let (orig_idx, item) = valid[cell.idx];
            draw_treemap_cell(
                key,
                orig_idx,
                item,
                cell.idx,
                cell.rect,
                total,
                unit,
                sel,
                pal,
                &mut shape,
                &mut overlays,
            );
        }
    }

    let stage = plot_stage(key, stage_w, stage_h, shape, overlays);
    chart_container(key, props.title.as_deref(), stage, None, pal)
}

#[allow(clippy::too_many_arguments)]
fn draw_treemap_cell(
    key: &str,
    orig_idx: usize,
    item: &TreemapItem,
    series_idx: usize,
    raw: Rect,
    total: f64,
    unit: Option<&str>,
    sel: Option<&str>,
    pal: &DiagramPalette,
    shape: &mut Shape,
    overlays: &mut Vec<El>,
) {
    let r = Rect {
        x: raw.x + 1.0,
        y: raw.y + 1.0,
        w: (raw.w - 2.0).max(0.0),
        h: (raw.h - 2.0).max(0.0),
    };
    if r.w < 2.0 || r.h < 2.0 {
        return;
    }

    let cid = item.id.clone().unwrap_or_else(|| format!("tm:{orig_idx}"));
    let dimmed = sel.is_some() && sel != Some(cid.as_str());
    let up = paint_of(pal, UnitState::parse(item.state.as_deref()), series_idx);
    let op = if dimmed { up.opacity * 0.28 } else { up.opacity };
    let stroke_w = if sel == Some(cid.as_str()) { 2.0 } else { 1.0 };

    let prev = std::mem::replace(shape, Shape::new());
    let border = Path::new()
        .move_to([r.x, r.y])
        .line_to([r.right(), r.y])
        .line_to([r.right(), r.bottom()])
        .line_to([r.x, r.bottom()])
        .close();
    *shape = prev
        .rounded_rect([r.x, r.y, r.w, r.h], 3.0, up.stroke.alpha(0.24 * op))
        .stroke_path(&border, stroke_w, LineCap::Butt, up.stroke.alpha(0.85 * op));

    let pct = if total > 0.0 {
        (item.value / total) * 100.0
    } else {
        0.0
    };
    let val_str = with_unit(item.value, unit);
    let mut tip = format!("{}: {val_str} ({}%)", item.label, num(pct.round()));
    if let Some(g) = item.group.as_deref().filter(|g| !g.trim().is_empty()) {
        tip = format!("{g} · {tip}");
    }

    let k_owned = key.to_string();
    let cid_c = cid.clone();
    let mut hit = el()
        .key(format!("{key}/tmc/{orig_idx}"))
        .absolute(r.x, r.y)
        .size(r.w, r.h)
        .clip_soft(0.0)
        .cursor(Cursor::Pointer)
        .help(tip)
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            toggle_unit(st, &k_owned, &cid_c);
        });

    // Render clipped label + value inside cells meeting React's `w >= 72 && h >= 36` threshold.
    if r.w >= 72.0 && r.h >= 36.0 {
        let mut inner = col()
            .w_full()
            .h_full()
            .padding(5.0)
            .gap(1.0)
            .clip_soft(0.0)
            .inert()
            .child(
                text(item.label.clone())
                    .font(label_medium_style())
                    .color(pal.text.alpha(op))
                    .single_line()
                    .truncate(),
            )
            .child(
                text(val_str)
                    .font(axis_mono_style())
                    .color(pal.text_muted.alpha(op))
                    .single_line()
                    .truncate(),
            );
        if r.h >= 54.0 {
            inner = inner.child(
                text(format!("{}%", num(pct.round())))
                    .font(axis_mono_style())
                    .color(pal.text_faint.alpha(op))
                    .single_line()
                    .truncate(),
            );
        }
        hit = hit.child(inner);
    }

    overlays.push(hit);
}

// ===========================================================================
// 2. Sankey (cycle-free multi-column relaxation + cubic-Bezier ribbons)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SankeyProps {
    title: Option<String>,
    nodes: Vec<SankeyNode>,
    flows: Vec<SankeyFlow>,
    unit: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
struct SankeyNode {
    id: String,
    label: String,
    stage: Option<usize>,
    state: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
struct SankeyFlow {
    from: String,
    to: String,
    value: f64,
    label: Option<String>,
    state: Option<String>,
}

struct SkNode {
    id: String,
    label: String,
    state: UnitState,
    col: usize,
    value: f64,
    x: f32,
    y: f32,
    h: f32,
}

struct SkLink {
    src: usize,
    dst: usize,
    value: f64,
    label: Option<String>,
    state: UnitState,
    y0: f32,
    y1: f32,
    thickness: f32,
}

/// Filter dangling/non-positive flows and strip cycle-forming back-edges.
fn acyclic_flows(node_idx: &HashMap<String, usize>, flows: &[SankeyFlow]) -> Vec<(usize, usize, SankeyFlow)> {
    let n = node_idx.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut accepted = Vec::new();

    for f in flows {
        if !f.value.is_finite() || f.value <= 0.0 {
            continue;
        }
        let (Some(&u), Some(&v)) = (node_idx.get(&f.from), node_idx.get(&f.to)) else {
            continue;
        };
        if u == v {
            continue;
        }
        // Reject edge u -> v if v can already reach u.
        if can_reach(&adj, v, u) {
            continue;
        }
        adj[u].push(v);
        accepted.push((u, v, f.clone()));
    }
    accepted
}

fn can_reach(adj: &[Vec<usize>], start: usize, target: usize) -> bool {
    let mut stack = vec![start];
    let mut seen = HashSet::new();
    while let Some(u) = stack.pop() {
        if u == target {
            return true;
        }
        if seen.insert(u) {
            for &nxt in &adj[u] {
                stack.push(nxt);
            }
        }
    }
    false
}

fn render_sankey(
    s: &State,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: SankeyProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    if props.nodes.is_empty() || props.flows.is_empty() {
        return empty_diagram(key, props.title.as_deref(), "No Sankey flows", pal);
    }

    let mut node_idx: HashMap<String, usize> = HashMap::new();
    for (i, n) in props.nodes.iter().enumerate() {
        node_idx.entry(n.id.clone()).or_insert(i);
    }
    let clean_flows = acyclic_flows(&node_idx, &props.flows);
    if clean_flows.is_empty() {
        return empty_diagram(key, props.title.as_deref(), "No valid Sankey flows", pal);
    }

    let n = props.nodes.len();
    let mut in_sum = vec![0.0_f64; n];
    let mut out_sum = vec![0.0_f64; n];
    let mut out_edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_edges: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (li, &(u, v, ref f)) in clean_flows.iter().enumerate() {
        out_sum[u] += f.value;
        in_sum[v] += f.value;
        out_edges[u].push(li);
        in_edges[v].push(li);
    }

    // Assign column depth via longest path (or explicit stage).
    let mut depth = vec![0_usize; n];
    for _ in 0..n {
        let mut changed = false;
        for &(u, v, _) in &clean_flows {
            if depth[v] < depth[u] + 1 {
                depth[v] = depth[u] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for (i, node) in props.nodes.iter().enumerate() {
        if let Some(st) = node.stage {
            depth[i] = st;
        }
    }
    let max_col = depth.iter().copied().max().unwrap_or(0);
    // Justify pure sinks with no explicit stage to the rightmost column (matches d3-sankey justify).
    for i in 0..n {
        if props.nodes[i].stage.is_none() && out_edges[i].is_empty() && !in_edges[i].is_empty() {
            depth[i] = max_col;
        }
    }

    let mut cols: Vec<Vec<usize>> = vec![Vec::new(); max_col + 1];
    for i in 0..n {
        cols[depth[i]].push(i);
    }
    let max_in_col = cols.iter().map(Vec::len).max().unwrap_or(1);

    const NODE_W: f32 = 12.0;
    const NODE_PAD: f32 = 16.0;
    const PAD_X: f32 = 14.0;
    const PAD_Y: f32 = 14.0;
    let stage_w = ((max_col + 1) as f32 * 175.0).clamp(540.0, 860.0);
    let inner_h = ((max_in_col as f32) * 42.0).clamp(240.0, 480.0);
    let stage_h = inner_h + PAD_Y * 2.0;

    let mut sk_nodes: Vec<SkNode> = props
        .nodes
        .iter()
        .enumerate()
        .map(|(i, nd)| SkNode {
            id: nd.id.clone(),
            label: nd.label.clone(),
            state: UnitState::parse(nd.state.as_deref()),
            col: depth[i],
            value: in_sum[i].max(out_sum[i]).max(1e-6),
            x: 0.0,
            y: 0.0,
            h: 0.0,
        })
        .collect();

    // Compute horizontal column x and vertical scale ky fitting all columns.
    let col_span = (stage_w - PAD_X * 2.0 - NODE_W).max(1.0);
    let mut ky = f64::INFINITY;
    for (ci, members) in cols.iter().enumerate() {
        let col_x = if max_col == 0 {
            PAD_X
        } else {
            PAD_X + (ci as f32) * (col_span / (max_col as f32))
        };
        let sum_v: f64 = members.iter().map(|&i| sk_nodes[i].value).sum();
        let avail = (inner_h - NODE_PAD * (members.len().saturating_sub(1) as f32)).max(24.0) as f64;
        if sum_v > 0.0 {
            ky = ky.min(avail / sum_v);
        }
        for &i in members {
            sk_nodes[i].x = col_x;
        }
    }
    if !ky.is_finite() || ky <= 0.0 {
        ky = 1.0;
    }

    // Initial vertical placement per column.
    for members in &cols {
        let mut y = PAD_Y;
        for &i in members {
            let h = ((sk_nodes[i].value * ky) as f32).max(6.0);
            sk_nodes[i].y = y;
            sk_nodes[i].h = h;
            y += h + NODE_PAD;
        }
    }

    // Iterative barycenter relaxation (12 sweeps forward/backward) + collision resolution.
    for iter in 0..12 {
        let alpha = 0.5_f32.powi((iter / 2) as i32).max(0.15);
        // Forward sweep (left -> right).
        for ci in 1..=max_col {
            for &i in &cols[ci] {
                let mut w_sum = 0.0_f32;
                let mut y_sum = 0.0_f32;
                for &li in &in_edges[i] {
                    let (u, _, ref f) = clean_flows[li];
                    let w = f.value as f32;
                    let cy = sk_nodes[u].y + sk_nodes[u].h * 0.5;
                    y_sum += cy * w;
                    w_sum += w;
                }
                if w_sum > 0.0 {
                    let target = y_sum / w_sum - sk_nodes[i].h * 0.5;
                    sk_nodes[i].y += (target - sk_nodes[i].y) * alpha;
                }
            }
            resolve_column_collisions(&mut sk_nodes, &cols[ci], PAD_Y, PAD_Y + inner_h, NODE_PAD);
        }
        // Backward sweep (right -> left).
        for ci in (0..max_col).rev() {
            for &i in &cols[ci] {
                let mut w_sum = 0.0_f32;
                let mut y_sum = 0.0_f32;
                for &li in &out_edges[i] {
                    let (_, v, ref f) = clean_flows[li];
                    let w = f.value as f32;
                    let cy = sk_nodes[v].y + sk_nodes[v].h * 0.5;
                    y_sum += cy * w;
                    w_sum += w;
                }
                if w_sum > 0.0 {
                    let target = y_sum / w_sum - sk_nodes[i].h * 0.5;
                    sk_nodes[i].y += (target - sk_nodes[i].y) * alpha;
                }
            }
            resolve_column_collisions(&mut sk_nodes, &cols[ci], PAD_Y, PAD_Y + inner_h, NODE_PAD);
        }
    }

    // Build link vertical anchors ordered by neighbor y to minimize ribbon crossings.
    let mut links: Vec<SkLink> = clean_flows
        .iter()
        .map(|&(u, v, ref f)| SkLink {
            src: u,
            dst: v,
            value: f.value,
            label: f.label.clone(),
            state: UnitState::parse(f.state.as_deref()),
            y0: 0.0,
            y1: 0.0,
            thickness: ((f.value * ky) as f32).max(2.0),
        })
        .collect();

    for u in 0..n {
        let mut outs = out_edges[u].clone();
        outs.sort_by(|&a, &b| sk_nodes[links[a].dst].y.total_cmp(&sk_nodes[links[b].dst].y));
        let mut acc = sk_nodes[u].y;
        for li in outs {
            links[li].y0 = acc;
            acc += links[li].thickness;
        }

        let mut ins = in_edges[u].clone();
        ins.sort_by(|&a, &b| sk_nodes[links[a].src].y.total_cmp(&sk_nodes[links[b].src].y));
        let mut acc_in = sk_nodes[u].y;
        for li in ins {
            links[li].y1 = acc_in;
            acc_in += links[li].thickness;
        }
    }

    let sel = selected_unit(s, key);
    let unit = props.unit.as_deref();
    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // Draw weighted cubic-Bezier ribbons.
    for (li, lk) in links.iter().enumerate() {
        let src = &sk_nodes[lk.src];
        let dst = &sk_nodes[lk.dst];
        let x0 = src.x + NODE_W;
        let x1 = dst.x;
        let mid_x = (x0 + x1) * 0.5;

        let link_id = format!("flow:{li}");
        let incident = match sel {
            None => true,
            Some(sel_id) => sel_id == link_id || sel_id == src.id || sel_id == dst.id,
        };

        let base_c = pal.series_color(lk.src);
        let up = unit_paint(pal, lk.state, base_c);
        let fill_alpha = if sel.is_some() {
            if incident { 0.52 } else { 0.07 }
        } else {
            0.26 * up.opacity
        };

        let ribbon = Path::new()
            .move_to([x0, lk.y0])
            .cubic_to([mid_x, lk.y0], [mid_x, lk.y1], [x1, lk.y1])
            .line_to([x1, lk.y1 + lk.thickness])
            .cubic_to(
                [mid_x, lk.y1 + lk.thickness],
                [mid_x, lk.y0 + lk.thickness],
                [x0, lk.y0 + lk.thickness],
            )
            .close();
        shape = shape.fill_path(&ribbon, up.stroke.alpha(fill_alpha));

        let mid_y = (lk.y0 + lk.y1 + lk.thickness) * 0.5;
        let mut tip = format!("{} → {}: {}", src.label, dst.label, with_unit(lk.value, unit));
        if let Some(lbl) = lk.label.as_deref().filter(|l| !l.trim().is_empty()) {
            tip = format!("{lbl} · {tip}");
            overlays.push(masked_label_el(
                format!("{key}/skflbl/{li}"),
                mid_x,
                mid_y,
                (x1 - x0 - 16.0).clamp(36.0, 120.0),
                truncate_chars(lbl, 18),
                pal,
            ));
        }

        let k_owned = key.to_string();
        let lid = link_id.clone();
        overlays.push(
            el().key(format!("{key}/skf/{li}"))
                .absolute(mid_x - 18.0, mid_y - (lk.thickness * 0.5).max(8.0))
                .size(36.0, lk.thickness.max(16.0))
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    toggle_unit(st, &k_owned, &lid);
                }),
        );
    }

    // Draw nodes and labels.
    for (ni, nd) in sk_nodes.iter().enumerate() {
        let up = paint_of(pal, nd.state, ni);
        let incident = match sel {
            None => true,
            Some(sel_id) => {
                sel_id == nd.id
                    || out_edges[ni].iter().any(|&li| {
                        let lk = &links[li];
                        sel_id == sk_nodes[lk.dst].id || sel_id == format!("flow:{li}")
                    })
                    || in_edges[ni].iter().any(|&li| {
                        let lk = &links[li];
                        sel_id == sk_nodes[lk.src].id || sel_id == format!("flow:{li}")
                    })
            }
        };
        let op = if incident { up.opacity } else { 0.25 };

        shape = shape.rounded_rect([nd.x, nd.y, NODE_W, nd.h], 2.5, up.stroke.alpha(0.88 * op));

        let val_str = with_unit(nd.value, unit);
        let tip = format!("{}: {val_str}", nd.label);
        let k_owned = key.to_string();
        let nid = nd.id.clone();
        overlays.push(
            el().key(format!("{key}/skn/{ni}"))
                .absolute(nd.x - 2.0, nd.y)
                .size(NODE_W + 4.0, nd.h.max(14.0))
                .cursor(Cursor::Pointer)
                .help(tip)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    toggle_unit(st, &k_owned, &nid);
                }),
        );

        let cy = nd.y + nd.h * 0.5;
        let lbl_text = format!("{}  {}", truncate_chars(&nd.label, 18), val_str);
        if nd.col == max_col && max_col > 0 {
            overlays.push(right_label_el(
                format!("{key}/sknlbl/{ni}"),
                nd.x - 6.0,
                cy,
                148.0,
                lbl_text,
                axis_style(),
                pal.text.alpha(op),
            ));
        } else {
            overlays.push(left_label_el(
                format!("{key}/sknlbl/{ni}"),
                nd.x + NODE_W + 6.0,
                cy,
                148.0,
                lbl_text,
                axis_style(),
                pal.text.alpha(op),
            ));
        }
    }

    let stage = plot_stage(key, stage_w, stage_h, shape, overlays);
    chart_container(key, props.title.as_deref(), stage, None, pal)
}

fn resolve_column_collisions(
    nodes: &mut [SkNode],
    col: &[usize],
    min_y: f32,
    max_y: f32,
    pad: f32,
) {
    if col.is_empty() {
        return;
    }
    let mut order = col.to_vec();
    order.sort_by(|&a, &b| nodes[a].y.total_cmp(&nodes[b].y));

    let mut y = min_y;
    for &i in &order {
        if nodes[i].y < y {
            nodes[i].y = y;
        }
        y = nodes[i].y + nodes[i].h + pad;
    }

    // Push back up if bottom overflows max_y.
    let last = *order.last().unwrap();
    let overflow = (nodes[last].y + nodes[last].h) - max_y;
    if overflow > 0.0 {
        nodes[last].y -= overflow;
        for w in (0..order.len().saturating_sub(1)).rev() {
            let a = order[w];
            let b = order[w + 1];
            let overlap = (nodes[a].y + nodes[a].h + pad) - nodes[b].y;
            if overlap > 0.0 {
                nodes[a].y -= overlap;
            }
        }
    }
}

// ===========================================================================
// 3. Venn (2-set and 3-set overlapping translucent circles + overlaps)
// ===========================================================================

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct VennProps {
    title: Option<String>,
    sets: Vec<VennSet>,
    overlaps: Vec<VennOverlap>,
    unit: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct VennSet {
    id: String,
    label: String,
    size: Option<f64>,
    state: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct VennOverlap {
    sets: Vec<String>,
    label: Option<String>,
    size: Option<f64>,
    state: Option<String>,
}

fn render_venn(
    s: &State,
    props_val: &serde_json::Value,
    key: &str,
    pal: &DiagramPalette,
) -> El {
    let props: VennProps = serde_json::from_value(props_val.clone()).unwrap_or_default();
    if props.sets.is_empty() {
        return empty_diagram(key, props.title.as_deref(), "No Venn sets", pal);
    }

    let sets = &props.sets[..props.sets.len().min(3)];
    let n = sets.len();
    let unit = props.unit.as_deref();
    let sel = selected_unit(s, key);

    let (stage_w, stage_h, r, centers, label_pos): (f32, f32, f32, Vec<[f32; 2]>, Vec<[f32; 2]>) =
        match n {
            1 => (
                360.0,
                240.0,
                84.0,
                vec![[180.0, 114.0]],
                vec![[180.0, 114.0]],
            ),
            2 => {
                let cx = 230.0_f32;
                let cy = 122.0_f32;
                let rad = 88.0_f32;
                (
                    460.0,
                    256.0,
                    rad,
                    vec![[cx - 56.0, cy], [cx + 56.0, cy]],
                    vec![[cx - 88.0, cy], [cx + 88.0, cy]],
                )
            }
            _ => {
                let cx = 230.0_f32;
                let cy = 160.0_f32;
                let side = 112.0_f32;
                let circum = side / 3.0_f32.sqrt();
                let rad = 84.0_f32;
                let angles = [-PI * 0.5, 5.0 * PI / 6.0, PI / 6.0];
                let ctrs: Vec<[f32; 2]> = angles
                    .iter()
                    .map(|&a| [cx + circum * a.cos(), cy + circum * a.sin()])
                    .collect();
                let lbls: Vec<[f32; 2]> = angles
                    .iter()
                    .map(|&a| [cx + (circum + 34.0) * a.cos(), cy + (circum + 34.0) * a.sin()])
                    .collect();
                (460.0, 316.0, rad, ctrs, lbls)
            }
        };

    let mut set_index: HashMap<&str, usize> = HashMap::new();
    for (i, st) in sets.iter().enumerate() {
        set_index.insert(st.id.as_str(), i);
    }

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // Draw translucent circles and set labels.
    for (i, st) in sets.iter().enumerate() {
        let [cx, cy] = centers[i];
        let up = paint_of(pal, UnitState::parse(st.state.as_deref()), i);
        let dimmed = sel.is_some() && sel != Some(st.id.as_str());
        let op = if dimmed { up.opacity * 0.28 } else { up.opacity };
        let stroke_w = if sel == Some(st.id.as_str()) { 2.5 } else { 1.75 };

        let circ = circle_path(cx, cy, r);
        shape = shape
            .fill_path(&circ, up.stroke.alpha(0.18 * op))
            .stroke_path(&circ, stroke_w, LineCap::Round, up.stroke.alpha(op));

        let [lx, ly] = label_pos[i];
        let size_str = st.size.map(|v| with_unit(v, unit));
        let tip = match &size_str {
            Some(sz) => format!("{}: {sz}", st.label),
            None => st.label.clone(),
        };

        let k_owned = key.to_string();
        let sid = st.id.clone();
        let mut lbl_box = col()
            .key(format!("{key}/vset/{i}"))
            .absolute((lx - 54.0).clamp(4.0, stage_w - 112.0), (ly - 18.0).clamp(4.0, stage_h - 40.0))
            .w(108.0)
            .items_center()
            .gap(1.0)
            .cursor(Cursor::Pointer)
            .help(tip)
            .on_press(move |state: &mut State, _tx: &mut Tx| {
                toggle_unit(state, &k_owned, &sid);
            })
            .child(
                text(truncate_chars(&st.label, 16))
                    .font(label_medium_style())
                    .color(pal.text.alpha(op))
                    .single_line()
                    .truncate(),
            );
        if let Some(sz) = size_str {
            lbl_box = lbl_box.child(
                text(sz)
                    .font(label_mono_style())
                    .color(up.stroke.alpha(op))
                    .single_line(),
            );
        }
        overlays.push(lbl_box);
    }

    // Draw intersection/overlap counts & labels, dropping dangling streaming references.
    let center_all = [
        centers.iter().map(|c| c[0]).sum::<f32>() / (n as f32),
        centers.iter().map(|c| c[1]).sum::<f32>() / (n as f32),
    ];

    for (oi, ov) in props.overlaps.iter().enumerate() {
        let mut idxs: Vec<usize> = ov
            .sets
            .iter()
            .filter_map(|id| set_index.get(id.as_str()).copied())
            .collect();
        idxs.sort_unstable();
        idxs.dedup();
        if idxs.len() < 2 {
            continue;
        }

        let [ox, oy] = if idxs.len() == 2 && n == 3 {
            let a = centers[idxs[0]];
            let b = centers[idxs[1]];
            let third = (0..3).find(|i| !idxs.contains(i)).unwrap_or(0);
            let c = centers[third];
            let mx = (a[0] + b[0]) * 0.5;
            let my = (a[1] + b[1]) * 0.5;
            let dx = mx - c[0];
            let dy = my - c[1];
            let len = (dx * dx + dy * dy).sqrt().max(1.0);
            // Push 2-set lens centroid 26px away from the 3rd circle.
            [mx + (dx / len) * 26.0, my + (dy / len) * 26.0]
        } else if idxs.len() == 2 {
            let a = centers[idxs[0]];
            let b = centers[idxs[1]];
            [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5]
        } else {
            center_all
        };

        let ov_id = format!("ov:{oi}");
        let related = match sel {
            None => true,
            Some(sel_id) => sel_id == ov_id || ov.sets.iter().any(|id| id == sel_id),
        };
        let op = if related { 1.0 } else { 0.25 };

        let names: Vec<&str> = idxs.iter().map(|&i| sets[i].label.as_str()).collect();
        let primary = ov
            .size
            .map(|v| with_unit(v, unit))
            .or_else(|| ov.label.clone())
            .unwrap_or_else(|| "∩".to_string());
        let secondary = if ov.size.is_some() {
            ov.label.as_deref().map(|l| truncate_chars(l, 12))
        } else {
            None
        };
        let mut tip = format!("{} ∩: {primary}", names.join(" ∩ "));
        if let Some(ref lbl) = secondary {
            tip.push_str(&format!(" ({lbl})"));
        }

        let k_owned = key.to_string();
        let oid = ov_id.clone();
        let mut ov_el = col()
            .key(format!("{key}/vov/{oi}"))
            .absolute((ox - 40.0).clamp(4.0, stage_w - 84.0), (oy - 14.0).clamp(4.0, stage_h - 32.0))
            .w(80.0)
            .items_center()
            .cursor(Cursor::Pointer)
            .help(tip)
            .on_press(move |state: &mut State, _tx: &mut Tx| {
                toggle_unit(state, &k_owned, &oid);
            })
            .child(
                text(primary)
                    .font(label_mono_style())
                    .color(pal.text.alpha(op))
                    .single_line()
                    .truncate(),
            );
        if let Some(sec) = secondary {
            ov_el = ov_el.child(
                text(sec)
                    .font(axis_style())
                    .color(pal.text_muted.alpha(op))
                    .single_line()
                    .truncate(),
            );
        }
        overlays.push(ov_el);
    }

    let stage = plot_stage(key, stage_w, stage_h, shape, overlays);
    chart_container(key, props.title.as_deref(), stage, None, pal)
}
