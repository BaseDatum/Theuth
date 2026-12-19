//! Process & architecture diagrams: Loop, Layers, Journey, Fishbone, and Swimlane.
//! Lane: `session-surface-diagrams-graphs`.
//! React source:
//! `crates/desktop/ui/src/components/chat/surface/diagrams/{Loop,Layers,Journey,Fishbone,Swimlane}.tsx`.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::f32::consts::{FRAC_PI_2, TAU};

use rune::{Align, Cx, El, LineCap, Path, Shape, col};

use crate::app::State;
use crate::session::surface::parse::{json_value_hash, str_hash};
use crate::theme::{Tok, tok, weight};

use super::graph::{
    BETWEEN_LAYERS, CORNER_R, Direction, FONT_PX, LABEL_PX, LINE_PX, LayoutEdgeIn, LayoutNodeIn,
    MARGIN, NODE_NODE, PAD_X, SUB_PX, TAG_PX, UnitState, active_unit, array_field,
    arrowhead_closed, circle_path, dashed_style, diagram_stage, diagram_title, draw_node_shape,
    empty_state, f32_field, layout_sugiyama, masked_label_el, mono_style, pinned_text,
    polyline_midpoint, rounded_polyline_path, rounded_rect_path, sans_style, series_color,
    str_field, text_width, unit_hit_target, unit_paint, wrap_lines,
};

// ---------------------------------------------------------------------------
// Public frozen seam
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, kind: &str, props: &serde_json::Value, key: &str) -> El {
    let dark = cx.system_dark();
    let props_hash = json_value_hash(props);
    let active_hash = active_unit(s, key).map(str_hash);
    rune::memo(
        format!("{key}/memo"),
        (kind, props_hash, dark, active_hash),
        || {
            let t = tok(cx);
            let inner = match kind {
                "Loop" => render_loop(s, t, props, key),
                "Layers" => render_layers(s, t, props, key),
                "Journey" => render_journey(s, t, props, key),
                "Fishbone" => render_fishbone(s, t, props, key),
                "Swimlane" => render_swimlane(s, t, props, key),
                _ => empty_state(&format!("Unsupported process diagram kind: {kind}"), t, key),
            };
            col().child(inner)
        },
    )
}

// ---------------------------------------------------------------------------
// 1. Loop (`diagrams/Loop.tsx`) — causal / feedback ring with +/- polarity
// ---------------------------------------------------------------------------

const LOOP_BOX_W: f32 = 104.0;
const LOOP_BOX_H: f32 = 36.0;

#[derive(Clone, Debug)]
struct LoopStep {
    id: String,
    label: String,
    sub: Option<String>,
    polarity: Option<String>,
    edge_label: Option<String>,
    state: UnitState,
}

fn render_loop(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let raw_steps = array_field(props, "steps");
    if raw_steps.is_empty() {
        return empty_state("Empty loop diagram", t, key);
    }
    let title = str_field(props, "title");
    let hub = str_field(props, "hub").or_else(|| str_field(props, "center"));
    let hub_polarity = str_field(props, "polarity");

    let mut steps: Vec<LoopStep> = Vec::with_capacity(raw_steps.len());
    for (i, item) in raw_steps.iter().enumerate() {
        let (id, label, sub, polarity, edge_label, state) = if let Some(bare) = item.as_str() {
            (format!("step-{i}"), bare.to_owned(), None, None, None, UnitState::Default)
        } else {
            let id = str_field(item, "id")
                .map(str::to_owned)
                .unwrap_or_else(|| format!("step-{i}"));
            let label = str_field(item, "label").unwrap_or(&id).to_owned();
            let sub = str_field(item, "sub")
                .or_else(|| str_field(item, "detail"))
                .map(str::to_owned);
            let polarity = str_field(item, "polarity")
                .or_else(|| str_field(item, "sign"))
                .map(str::to_owned);
            let edge_label = str_field(item, "edge")
                .or_else(|| str_field(item, "edge_label"))
                .map(str::to_owned);
            let state = UnitState::parse(str_field(item, "state"));
            (id, label, sub, polarity, edge_label, state)
        };
        steps.push(LoopStep {
            id,
            label,
            sub,
            polarity,
            edge_label,
            state,
        });
    }

    let n = steps.len();
    let r = (n as f32 * 28.0).max(110.0);
    let pad_x = LOOP_BOX_W * 0.5 + 24.0;
    let pad_y = LOOP_BOX_H * 0.5 + 24.0;
    let cx = r + pad_x;
    let cy = r + pad_y;
    let width = (cx * 2.0).ceil();
    let height = (cy * 2.0).ceil();

    let active = active_unit(s, key);
    let active_idx = active.and_then(|sel| steps.iter().position(|st| st.id == sel));

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // Subtle background orbit guide ring
    let guide = circle_path(cx, cy, r);
    shape = shape.stroke_path_styled(&guide, 1.0, &dashed_style(&[3.0, 5.0]), t.border_subtle);

    // Curved clockwise arc arrows between consecutive steps
    let step_angle = |i: usize| -FRAC_PI_2 + (i as f32 / n as f32) * TAU;
    let box_pad_ang = ((LOOP_BOX_W * 0.55) / r).min(TAU / (n as f32 * 2.4));

    for i in 0..n {
        let next = (i + 1) % n;
        let a0 = step_angle(i) + box_pad_ang;
        let a1 = step_angle(i) + (TAU / n as f32) - box_pad_ang;
        if a1 <= a0 + 0.05 {
            continue;
        }
        let is_lit = match active_idx {
            None => true,
            Some(ai) => ai == i || ai == next,
        };
        let op = if is_lit { 1.0 } else { 0.22 };
        let col = match steps[i].polarity.as_deref() {
            Some("+") => t.status_success_fg,
            Some("-") | Some("−") => t.status_danger_fg,
            _ if active_idx == Some(i) => t.fg_accent,
            _ => t.muted_foreground,
        };
        let sw = if active_idx == Some(i) { 1.8 } else { 1.4 };

        let arc = Path::arc([cx, cy], r, a0, a1);
        shape = shape.stroke_path(&arc, sw, LineCap::Round, col.alpha(col.a * op));

        // Arrowhead tangent to the arc at a1
        let tip = [cx + r * a1.cos(), cy + r * a1.sin()];
        let prev_a = a1 - 0.12;
        let from = [cx + r * prev_a.cos(), cy + r * prev_a.sin()];
        let ah = arrowhead_closed(tip, from, 7.5, 4.0);
        shape = shape.fill_path(&ah, col.alpha(col.a * op));

        // Optional polarity badge (`+` / `−`) or edge label at arc midpoint
        let mid_a = (a0 + a1) * 0.5;
        let badge_r = r + 15.0;
        let bx = cx + badge_r * mid_a.cos();
        let by = cy + badge_r * mid_a.sin();
        if let Some(pol) = &steps[i].polarity {
            let sym = if pol == "-" { "−" } else { pol.as_str() };
            let p_col = match pol.as_str() {
                "+" => t.status_success_fg,
                "-" | "−" => t.status_danger_fg,
                _ => t.fg_accent,
            };
            overlays.push(masked_label_el(
                bx,
                by,
                sym,
                p_col,
                t.card,
                LABEL_PX,
                true,
                op,
                format!("{key}-loop-pol-{i}"),
            ));
        } else if let Some(elbl) = &steps[i].edge_label {
            overlays.push(masked_label_el(
                bx,
                by,
                elbl,
                t.muted_foreground,
                t.card,
                TAG_PX,
                false,
                op,
                format!("{key}-loop-elbl-{i}"),
            ));
        }
    }

    // Center hub label + optional loop polarity indicator (e.g. `R` / `B` / `+` / `−`)
    if hub.is_some() || hub_polarity.is_some() {
        let hub_w = (r * 1.15).max(88.0);
        let has_pol = hub_polarity.is_some();
        if let Some(h_txt) = hub {
            overlays.push(pinned_text(
                cx - hub_w * 0.5,
                cy - if has_pol { 18.0 } else { 10.0 },
                hub_w,
                20.0,
                h_txt,
                sans_style(FONT_PX, 18.0, weight::SEMIBOLD),
                t.foreground,
                Align::Center,
                1.0,
                format!("{key}-loop-hub"),
            ));
        }
        if let Some(hp) = hub_polarity {
            let hp_col = match hp {
                "+" | "R" | "reinforcing" => t.status_success_fg,
                "-" | "−" | "B" | "balancing" => t.status_danger_fg,
                _ => t.fg_accent,
            };
            overlays.push(pinned_text(
                cx - hub_w * 0.5,
                cy + 4.0,
                hub_w,
                16.0,
                hp,
                mono_style(SUB_PX, 15.0, weight::BOLD),
                hp_col,
                Align::Center,
                1.0,
                format!("{key}-loop-hpol"),
            ));
        }
    }

    // Step boxes positioned clockwise around the circle
    for (i, st) in steps.iter().enumerate() {
        let a = step_angle(i);
        let sx = cx + r * a.cos() - LOOP_BOX_W * 0.5;
        let sy = cy + r * a.sin() - LOOP_BOX_H * 0.5;
        let is_sel = active_idx == Some(i);
        let is_lit = match active_idx {
            None => true,
            Some(ai) => ai == i || (ai + 1) % n == i || (i + 1) % n == ai,
        };
        let mut p = unit_paint(st.state, t, false);
        if is_sel {
            p.stroke = t.fg_accent;
            p.width = 2.0;
        }
        let op = p.opacity * if is_lit { 1.0 } else { 0.25 };
        shape = draw_node_shape(
            shape,
            "rounded",
            sx,
            sy,
            LOOP_BOX_W,
            LOOP_BOX_H,
            p.fill,
            p.stroke,
            p.width,
            op,
        );

        let y0 = if st.sub.is_some() { sy + 4.0 } else { sy + 9.0 };
        overlays.push(pinned_text(
            sx + 6.0,
            y0,
            LOOP_BOX_W - 12.0,
            16.0,
            st.label.as_str(),
            sans_style(LABEL_PX, 16.0, weight::MEDIUM),
            t.foreground,
            Align::Center,
            op,
            format!("{key}-loop-sl-{i}"),
        ));
        if let Some(sub) = &st.sub {
            overlays.push(pinned_text(
                sx + 6.0,
                sy + 20.0,
                LOOP_BOX_W - 12.0,
                13.0,
                sub.as_str(),
                mono_style(TAG_PX, 13.0, weight::NORMAL),
                t.muted_foreground,
                Align::Center,
                op,
                format!("{key}-loop-ss-{i}"),
            ));
        }
        overlays.push(unit_hit_target(
            sx,
            sy,
            LOOP_BOX_W,
            LOOP_BOX_H,
            key,
            &st.id,
            Some(&st.label),
            format!("{key}-loop-hit-{i}"),
        ));
    }

    let stage = diagram_stage(width, height, shape, overlays, key, "loop");
    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root.child(stage)
}

// ---------------------------------------------------------------------------
// 2. Layers (`diagrams/Layers.tsx`) — stacked architectural strata
// ---------------------------------------------------------------------------

const LAYERS_W: f32 = 560.0;
const LAYERS_GAP: f32 = 4.0;
const LAYERS_PAD: f32 = 12.0;
const CHIP_H: f32 = 20.0;
const CHIP_GAP: f32 = 6.0;

#[derive(Clone, Debug)]
struct LayerDef {
    id: String,
    label: String,
    items: Vec<String>,
    note: Option<String>,
    state: UnitState,
}

fn render_layers(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let raw_layers = array_field(props, "layers");
    if raw_layers.is_empty() {
        return empty_state("Empty layers diagram", t, key);
    }
    let title = str_field(props, "title");
    let direction = str_field(props, "direction").unwrap_or("top-down");

    let mut layers: Vec<LayerDef> = Vec::with_capacity(raw_layers.len());
    for (i, item) in raw_layers.iter().enumerate() {
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("layer-{i}"));
        let label = str_field(item, "label").unwrap_or(&id).to_owned();
        let items: Vec<String> = array_field(item, "items")
            .iter()
            .filter_map(|x| x.as_str().or_else(|| str_field(x, "label")).map(str::to_owned))
            .collect();
        let note = str_field(item, "note")
            .or_else(|| str_field(item, "sub"))
            .map(str::to_owned);
        let state = UnitState::parse(str_field(item, "state"));
        layers.push(LayerDef {
            id,
            label,
            items,
            note,
            state,
        });
    }
    if direction == "bottom-up" {
        layers.reverse();
    }

    let active = active_unit(s, key);
    let mut y = LAYERS_PAD;
    let mut band_ys: Vec<(f32, f32)> = Vec::with_capacity(layers.len());
    for l in &layers {
        let h = if l.items.is_empty() { 36.0 } else { 48.0 };
        band_ys.push((y, h));
        y += h + LAYERS_GAP;
    }
    let width = LAYERS_W + LAYERS_PAD * 2.0;
    let height = (y - LAYERS_GAP + LAYERS_PAD).ceil();

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    for (i, layer) in layers.iter().enumerate() {
        let (by, bh) = band_ys[i];
        let bx = LAYERS_PAD;
        let bw = LAYERS_W;
        let is_sel = active == Some(layer.id.as_str());
        let is_lit = active.is_none() || is_sel;
        let mut p = unit_paint(layer.state, t, true);
        if is_sel {
            p.stroke = t.fg_accent;
            p.width = 2.0;
            p.fill = t.fg_accent.alpha(0.08);
        }
        let op = p.opacity * if is_lit { 1.0 } else { 0.35 };

        let bp = rounded_rect_path(bx, by, bw, bh, 6.0);
        shape = shape.fill_path(&bp, p.fill.alpha(p.fill.a * op));
        shape = shape.stroke_path(&bp, p.width, LineCap::Round, p.stroke.alpha(p.stroke.a * op));

        // Left layer label
        let lbl_w = (text_width(&layer.label, FONT_PX, false) + 12.0).clamp(88.0, 164.0);
        overlays.push(pinned_text(
            bx + 12.0,
            by + (bh - LINE_PX) * 0.5,
            lbl_w,
            LINE_PX,
            layer.label.as_str(),
            sans_style(FONT_PX, LINE_PX, weight::SEMIBOLD),
            t.foreground,
            Align::Start,
            op,
            format!("{key}-lay-l-{i}"),
        ));

        // Right-aligned note width reservation
        let note_w = layer
            .note
            .as_deref()
            .map(|n| (text_width(n, SUB_PX, false) + 12.0).min(150.0))
            .unwrap_or(0.0);
        if let Some(note) = &layer.note {
            overlays.push(pinned_text(
                bx + bw - note_w - 10.0,
                by + (bh - 16.0) * 0.5,
                note_w,
                16.0,
                note.as_str(),
                sans_style(SUB_PX, 15.0, weight::NORMAL),
                t.muted_foreground,
                Align::End,
                op,
                format!("{key}-lay-n-{i}"),
            ));
        }

        // Inline mono item chips with greedy fitting and `+n` overflow chip
        if !layer.items.is_empty() {
            let mut cx = bx + 12.0 + lbl_w + 8.0;
            let max_x = bx + bw - note_w - 16.0;
            let chip_y = by + (bh - CHIP_H) * 0.5;
            let mut shown = 0usize;
            for (ci, item) in layer.items.iter().enumerate() {
                let remaining = layer.items.len() - ci - 1;
                let overflow_reserve = if remaining > 0 { 42.0 } else { 0.0 };
                let cw = (text_width(item, TAG_PX, true) + 14.0).max(28.0);
                if cx + cw + overflow_reserve > max_x && shown > 0 {
                    break;
                }
                if cx + cw > max_x {
                    break;
                }
                let cp = rounded_rect_path(cx, chip_y, cw, CHIP_H, 4.0);
                shape = shape.fill_path(&cp, t.muted.alpha(0.55 * op));
                shape = shape.stroke_path(&cp, 1.0, LineCap::Round, t.border.alpha(op));
                overlays.push(pinned_text(
                    cx + 4.0,
                    chip_y + 2.0,
                    cw - 8.0,
                    CHIP_H - 4.0,
                    item.as_str(),
                    mono_style(TAG_PX, 14.0, weight::NORMAL),
                    t.foreground,
                    Align::Center,
                    op,
                    format!("{key}-lay-ch-{i}-{ci}"),
                ));
                cx += cw + CHIP_GAP;
                shown += 1;
            }
            let hidden = layer.items.len().saturating_sub(shown);
            if hidden > 0 {
                let ov_txt = format!("+{hidden}");
                let cw = (text_width(&ov_txt, TAG_PX, true) + 12.0).max(28.0);
                let cp = rounded_rect_path(cx, chip_y, cw, CHIP_H, 4.0);
                shape = shape.fill_path(&cp, t.muted.alpha(0.35 * op));
                shape = shape.stroke_path(&cp, 1.0, LineCap::Round, t.border_subtle.alpha(op));
                overlays.push(pinned_text(
                    cx + 2.0,
                    chip_y + 2.0,
                    cw - 4.0,
                    CHIP_H - 4.0,
                    ov_txt,
                    mono_style(TAG_PX, 14.0, weight::MEDIUM),
                    t.muted_foreground,
                    Align::Center,
                    op,
                    format!("{key}-lay-ov-{i}"),
                ));
            }
        }

        overlays.push(unit_hit_target(
            bx,
            by,
            bw,
            bh,
            key,
            &layer.id,
            Some(&layer.label),
            format!("{key}-lay-hit-{i}"),
        ));
    }

    let stage = diagram_stage(width, height, shape, overlays, key, "layers");
    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root.child(stage)
}

// ---------------------------------------------------------------------------
// 3. Journey (`diagrams/Journey.tsx`) — stages × rows + mood curve + pain points
// ---------------------------------------------------------------------------

const JRN_W: f32 = 640.0;
const JRN_LABEL_W: f32 = 88.0;
const JRN_HEADER_H: f32 = 32.0;
const JRN_ROW_H: f32 = 40.0;
const JRN_MOOD_H: f32 = 56.0;
const JRN_MOOD_AMP: f32 = 22.0;
const JRN_PAIN_H: f32 = 26.0;

#[derive(Clone, Debug)]
struct JourneyStage {
    id: String,
    label: String,
    mood: Option<f32>, // normalized -1.0..=1.0
    pains: Vec<String>,
    fields: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
struct JourneyRow {
    label: String,
    cells: Vec<String>,
}

fn normalize_mood(v: f32) -> f32 {
    if (-1.0..=1.0).contains(&v) {
        v
    } else if (1.0..=5.0).contains(&v) {
        (v - 3.0) / 2.0
    } else {
        (v / 100.0).clamp(-1.0, 1.0)
    }
}

fn render_journey(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let raw_stages = array_field(props, "stages");
    if raw_stages.is_empty() {
        return empty_state("Empty user journey", t, key);
    }
    let title = str_field(props, "title");

    let mut stages: Vec<JourneyStage> = Vec::with_capacity(raw_stages.len());
    let mut stage_idx_by_id: BTreeMap<String, usize> = BTreeMap::new();
    for (i, item) in raw_stages.iter().enumerate() {
        let id = str_field(item, "id")
            .or_else(|| str_field(item, "label"))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("stage-{i}"));
        let label = str_field(item, "label")
            .or_else(|| item.as_str())
            .unwrap_or(&id)
            .to_owned();
        let mood = f32_field(item, "mood")
            .or_else(|| f32_field(item, "emotion"))
            .or_else(|| f32_field(item, "score"))
            .map(normalize_mood);
        let mut pains: Vec<String> = Vec::new();
        if let Some(p) = str_field(item, "pain").or_else(|| str_field(item, "pain_point")) {
            pains.push(p.to_owned());
        }
        for p in array_field(item, "pains").iter().chain(array_field(item, "pain_points").iter()) {
            if let Some(txt) = p.as_str().or_else(|| str_field(p, "label")) {
                pains.push(txt.to_owned());
            }
        }
        let mut fields = BTreeMap::new();
        for fname in ["actions", "action", "touchpoint", "touchpoints", "thought", "thoughts", "detail"] {
            if let Some(val) = str_field(item, fname) {
                fields.insert(fname.to_owned(), val.to_owned());
            }
        }
        stage_idx_by_id.insert(id.clone(), i);
        stage_idx_by_id.insert(label.clone(), i);
        stages.push(JourneyStage {
            id,
            label,
            mood,
            pains,
            fields,
        });
    }

    // Top-level pain_points array if provided
    for p in array_field(props, "pain_points").iter().chain(array_field(props, "pains").iter()) {
        if let Some(st_ref) = str_field(p, "stage") {
            if let Some(&si) = stage_idx_by_id.get(st_ref) {
                if let Some(lbl) = str_field(p, "label").or_else(|| str_field(p, "text")) {
                    stages[si].pains.push(lbl.to_owned());
                }
            }
        }
    }

    // Explicit `rows` or derived from stage fields
    let mut rows: Vec<JourneyRow> = Vec::new();
    for r in array_field(props, "rows") {
        let label = str_field(r, "label").unwrap_or("").to_owned();
        let cells: Vec<String> = array_field(r, "cells")
            .iter()
            .map(|c| c.as_str().unwrap_or("").to_owned())
            .collect();
        rows.push(JourneyRow { label, cells });
    }
    if rows.is_empty() {
        let mut keys_present = Vec::new();
        for k in ["action", "actions", "touchpoint", "touchpoints", "thought", "thoughts", "detail"] {
            if stages.iter().any(|st| st.fields.contains_key(k)) {
                keys_present.push(k);
            }
        }
        for k in keys_present {
            let mut title_k = k.to_owned();
            if let Some(first) = title_k.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            let cells = stages
                .iter()
                .map(|st| st.fields.get(k).cloned().unwrap_or_default())
                .collect();
            rows.push(JourneyRow {
                label: title_k,
                cells,
            });
        }
    }

    let has_mood = stages.iter().any(|st| st.mood.is_some());
    let has_pains = stages.iter().any(|st| !st.pains.is_empty());

    let n_stages = stages.len();
    let grid_w = (JRN_W - JRN_LABEL_W - MARGIN * 2.0).max(n_stages as f32 * 96.0);
    let col_w = grid_w / n_stages as f32;
    let width = (JRN_LABEL_W + grid_w + MARGIN * 2.0).ceil();

    let rows_y = MARGIN + JRN_HEADER_H;
    let mood_y = rows_y + rows.len() as f32 * JRN_ROW_H;
    let pain_y = mood_y + if has_mood { JRN_MOOD_H } else { 0.0 };
    let height = (pain_y + if has_pains { JRN_PAIN_H } else { 0.0 } + MARGIN).ceil();

    let active = active_unit(s, key);
    let active_si = active.and_then(|sel| stages.iter().position(|st| st.id == sel));

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    let grid_x0 = MARGIN + JRN_LABEL_W;

    // Outer rounded grid frame
    let outer = rounded_rect_path(MARGIN, MARGIN, width - MARGIN * 2.0, height - MARGIN * 2.0, 8.0);
    shape = shape.fill_path(&outer, t.card);
    shape = shape.stroke_path(&outer, 1.0, LineCap::Round, t.border);

    // Header tint strip
    shape = shape.rounded_rect_corners(
        [MARGIN, MARGIN, width - MARGIN * 2.0, JRN_HEADER_H],
        [8.0, 8.0, 0.0, 0.0],
        t.muted.alpha(0.45),
    );

    // Highlight active stage column band
    if let Some(si) = active_si {
        let cx0 = grid_x0 + si as f32 * col_w;
        shape = shape.rect(
            [cx0, MARGIN, col_w, height - MARGIN * 2.0],
            t.fg_accent.alpha(0.08),
        );
    }

    // Vertical column dividers & stage headers
    for (si, st) in stages.iter().enumerate() {
        let cx0 = grid_x0 + si as f32 * col_w;
        let is_lit = active_si.is_none() || active_si == Some(si);
        let op = if is_lit { 1.0 } else { 0.35 };
        shape = shape.line(
            [cx0, MARGIN],
            [cx0, height - MARGIN],
            1.0,
            LineCap::Butt,
            t.border_subtle,
        );
        overlays.push(pinned_text(
            cx0 + 6.0,
            MARGIN + 6.0,
            col_w - 12.0,
            JRN_HEADER_H - 12.0,
            st.label.as_str(),
            sans_style(LABEL_PX, 16.0, weight::SEMIBOLD),
            if active_si == Some(si) {
                t.fg_accent
            } else {
                t.foreground
            },
            Align::Center,
            op,
            format!("{key}-jrn-sh-{si}"),
        ));
        overlays.push(unit_hit_target(
            cx0,
            MARGIN,
            col_w,
            height - MARGIN * 2.0,
            key,
            &st.id,
            Some(&st.label),
            format!("{key}-jrn-hit-{si}"),
        ));
    }

    // Horizontal rows
    for (ri, r) in rows.iter().enumerate() {
        let ry = rows_y + ri as f32 * JRN_ROW_H;
        shape = shape.line(
            [MARGIN, ry],
            [width - MARGIN, ry],
            1.0,
            LineCap::Butt,
            t.border_subtle,
        );
        overlays.push(pinned_text(
            MARGIN + 8.0,
            ry + 4.0,
            JRN_LABEL_W - 14.0,
            JRN_ROW_H - 8.0,
            r.label.as_str(),
            sans_style(SUB_PX, 15.0, weight::SEMIBOLD),
            t.muted_foreground,
            Align::Start,
            1.0,
            format!("{key}-jrn-rl-{ri}"),
        ));
        for (si, cell) in r.cells.iter().take(n_stages).enumerate() {
            if cell.is_empty() {
                continue;
            }
            let cx0 = grid_x0 + si as f32 * col_w;
            let is_lit = active_si.is_none() || active_si == Some(si);
            let op = if is_lit { 1.0 } else { 0.35 };
            let lines = wrap_lines(cell, ((col_w - 12.0) / 6.2).max(10.0) as usize);
            let shown_lines = lines.len().min(2);
            let block_h = shown_lines as f32 * 14.0;
            let y0 = ry + (JRN_ROW_H - block_h) * 0.5;
            for (li, line) in lines.iter().take(2).enumerate() {
                overlays.push(pinned_text(
                    cx0 + 6.0,
                    y0 + li as f32 * 14.0,
                    col_w - 12.0,
                    14.0,
                    line.as_str(),
                    sans_style(SUB_PX, 14.0, weight::NORMAL),
                    t.foreground,
                    Align::Center,
                    op,
                    format!("{key}-jrn-c-{ri}-{si}-{li}"),
                ));
            }
        }
    }

    // Emotion / mood curve row
    if has_mood {
        shape = shape.line(
            [MARGIN, mood_y],
            [width - MARGIN, mood_y],
            1.0,
            LineCap::Butt,
            t.border,
        );
        let mid_y = mood_y + JRN_MOOD_H * 0.5;
        let base_line = Path::new()
            .move_to([grid_x0 + 6.0, mid_y])
            .line_to([width - MARGIN - 6.0, mid_y]);
        shape = shape.stroke_path_styled(&base_line, 1.0, &dashed_style(&[4.0, 4.0]), t.border_strong);

        overlays.push(pinned_text(
            MARGIN + 8.0,
            mood_y + (JRN_MOOD_H - 16.0) * 0.5,
            JRN_LABEL_W - 14.0,
            16.0,
            "Mood",
            sans_style(SUB_PX, 15.0, weight::SEMIBOLD),
            t.muted_foreground,
            Align::Start,
            1.0,
            format!("{key}-jrn-mood-lbl"),
        ));

        let mut curve_pts: Vec<[f32; 2]> = Vec::new();
        let mut dot_info: Vec<(usize, [f32; 2], f32)> = Vec::new();
        for (si, st) in stages.iter().enumerate() {
            if let Some(m) = st.mood {
                let px = grid_x0 + (si as f32 + 0.5) * col_w;
                let py = mid_y - m * JRN_MOOD_AMP;
                curve_pts.push([px, py]);
                dot_info.push((si, [px, py], m));
            }
        }
        if curve_pts.len() >= 2 {
            let curve = rounded_polyline_path(&curve_pts, 14.0);
            shape = shape.stroke_path(&curve, 1.75, LineCap::Round, t.fg_accent);
        }
        for (si, pt, m) in dot_info {
            let is_lit = active_si.is_none() || active_si == Some(si);
            let op = if is_lit { 1.0 } else { 0.35 };
            let dot_col = if m > 0.2 {
                t.status_success_fg
            } else if m < -0.2 {
                t.status_danger_fg
            } else {
                t.fg_accent
            };
            let dot = circle_path(pt[0], pt[1], if active_si == Some(si) { 4.5 } else { 3.2 });
            shape = shape.fill_path(&dot, dot_col.alpha(op));
            shape = shape.stroke_path(&dot, 1.25, LineCap::Round, t.card.alpha(op));
        }
    }

    // Pain points row with red triangle markers
    if has_pains {
        shape = shape.line(
            [MARGIN, pain_y],
            [width - MARGIN, pain_y],
            1.0,
            LineCap::Butt,
            t.border_subtle,
        );
        overlays.push(pinned_text(
            MARGIN + 8.0,
            pain_y + 4.0,
            JRN_LABEL_W - 14.0,
            JRN_PAIN_H - 8.0,
            "Pain points",
            sans_style(SUB_PX, 15.0, weight::SEMIBOLD),
            t.status_danger_fg,
            Align::Start,
            1.0,
            format!("{key}-jrn-pain-lbl"),
        ));
        for (si, st) in stages.iter().enumerate() {
            if st.pains.is_empty() {
                continue;
            }
            let is_lit = active_si.is_none() || active_si == Some(si);
            let op = if is_lit { 1.0 } else { 0.3 };
            let cx0 = grid_x0 + si as f32 * col_w;
            let tri_cx = cx0 + 12.0;
            let tri_cy = pain_y + JRN_PAIN_H * 0.5;
            let tri = Path::new().polygon([
                [tri_cx, tri_cy - 5.0],
                [tri_cx + 5.0, tri_cy + 4.0],
                [tri_cx - 5.0, tri_cy + 4.0],
            ]);
            shape = shape.fill_path(&tri, t.status_danger_fg.alpha(op));

            let combined = st.pains.join("; ");
            overlays.push(pinned_text(
                cx0 + 20.0,
                pain_y + 4.0,
                (col_w - 24.0).max(20.0),
                JRN_PAIN_H - 8.0,
                combined.as_str(),
                sans_style(TAG_PX, 14.0, weight::MEDIUM),
                t.status_danger_fg,
                Align::Start,
                op,
                format!("{key}-jrn-pain-{si}"),
            ));
        }
    }

    let stage = diagram_stage(width, height, shape, overlays, key, "journey");
    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root.child(stage)
}

// ---------------------------------------------------------------------------
// 4. Fishbone (`diagrams/Fishbone.tsx`) — Ishikawa spine + 60° angled ribs
// ---------------------------------------------------------------------------

const FB_PAIR_GAP: f32 = 160.0;
const FB_HEAD_GAP: f32 = 80.0;
const FB_EFFECT_H: f32 = 40.0;
const FB_TICK: f32 = 24.0;
const FB_TICK_STEP: f32 = 24.0;
const FB_TICK_START: f32 = 28.0;
const FB_MAX_ITEMS: usize = 6;

#[derive(Clone, Debug)]
struct FishboneCat {
    id: String,
    label: String,
    causes: Vec<String>,
    state: UnitState,
}

fn render_fishbone(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let raw_cats = {
        let c = array_field(props, "categories");
        if !c.is_empty() {
            c
        } else {
            let b = array_field(props, "branches");
            if !b.is_empty() {
                b
            } else {
                array_field(props, "causes")
            }
        }
    };
    if raw_cats.is_empty() {
        return empty_state("Empty fishbone diagram", t, key);
    }
    let title = str_field(props, "title");
    let effect = str_field(props, "effect")
        .or_else(|| str_field(props, "head"))
        .unwrap_or("Effect");

    let mut cats: Vec<FishboneCat> = Vec::with_capacity(raw_cats.len());
    for (i, item) in raw_cats.iter().enumerate() {
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("cat-{i}"));
        let label = str_field(item, "label")
            .or_else(|| str_field(item, "category"))
            .or_else(|| str_field(item, "name"))
            .unwrap_or(&id)
            .to_owned();
        let causes: Vec<String> = array_field(item, "causes")
            .iter()
            .chain(array_field(item, "items").iter())
            .filter_map(|c| c.as_str().or_else(|| str_field(c, "label")).map(str::to_owned))
            .collect();
        let state = UnitState::parse(str_field(item, "state"));
        cats.push(FishboneCat {
            id,
            label,
            causes,
            state,
        });
    }

    let lean = 1.0_f32 / (60.0_f32.to_radians().tan()); // ≈ 0.57735
    let max_items_shown = cats
        .iter()
        .map(|c| c.causes.len().min(FB_MAX_ITEMS) + usize::from(c.causes.len() > FB_MAX_ITEMS))
        .max()
        .unwrap_or(1)
        .max(2);
    let rib_dy = FB_TICK_START + max_items_shown as f32 * FB_TICK_STEP + 24.0;
    let rib_dx = rib_dy * lean;

    let pairs = cats.len().div_ceil(2);
    let effect_w = (text_width(effect, FONT_PX, false) + 28.0).clamp(96.0, 180.0);
    let left_pad = rib_dx + 128.0;
    let spine_start_x = MARGIN + 16.0;
    let first_pair_x = spine_start_x + left_pad;
    let spine_end_x = first_pair_x + (pairs.saturating_sub(1) as f32) * FB_PAIR_GAP + FB_HEAD_GAP;
    let effect_x = spine_end_x + 4.0;

    let spine_y = MARGIN + 26.0 + rib_dy;
    let width = (effect_x + effect_w + MARGIN * 2.0).ceil();
    let height = (spine_y + rib_dy + 26.0 + MARGIN).ceil();

    let active = active_unit(s, key);

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // Main horizontal spine + arrowhead into Effect box
    shape = shape.line(
        [spine_start_x, spine_y],
        [spine_end_x, spine_y],
        2.0,
        LineCap::Round,
        t.foreground,
    );
    let spine_ah = arrowhead_closed([spine_end_x, spine_y], [spine_start_x, spine_y], 9.0, 5.0);
    shape = shape.fill_path(&spine_ah, t.foreground);

    // Effect box on the right
    let eff_y = spine_y - FB_EFFECT_H * 0.5;
    shape = draw_node_shape(
        shape,
        "rounded",
        effect_x,
        eff_y,
        effect_w,
        FB_EFFECT_H,
        t.fg_accent.alpha(0.10),
        t.fg_accent,
        1.75,
        1.0,
    );
    overlays.push(pinned_text(
        effect_x + 8.0,
        eff_y + 4.0,
        effect_w - 16.0,
        FB_EFFECT_H - 8.0,
        effect,
        sans_style(FONT_PX, LINE_PX, weight::SEMIBOLD),
        t.foreground,
        Align::Center,
        1.0,
        format!("{key}-fb-effect"),
    ));

    // Category ribs alternating top (even) / bottom (odd)
    for (ci, cat) in cats.iter().enumerate() {
        let pair_idx = ci / 2;
        let is_top = ci % 2 == 0;
        let sign = if is_top { -1.0f32 } else { 1.0f32 };
        let anchor_x = first_pair_x + pair_idx as f32 * FB_PAIR_GAP + if is_top { 0.0 } else { 22.0 };
        let tip_x = anchor_x - rib_dx;
        let tip_y = spine_y + sign * rib_dy;

        let is_sel = active == Some(cat.id.as_str());
        let is_lit = active.is_none() || is_sel;
        let op = if is_lit { 1.0 } else { 0.25 };
        let rib_col = if is_sel {
            t.fg_accent
        } else if cat.state != UnitState::Default {
            unit_paint(cat.state, t, false).stroke
        } else {
            series_color(t, ci)
        };

        // Diagonal category rib
        shape = shape.line(
            [tip_x, tip_y],
            [anchor_x, spine_y],
            if is_sel { 2.0 } else { 1.5 },
            LineCap::Round,
            rib_col.alpha(op),
        );

        // Category badge at rib tip
        let cat_w = (text_width(&cat.label, LABEL_PX, false) + 18.0).max(68.0);
        let cat_h = 24.0;
        let cat_x = tip_x - cat_w * 0.5;
        let cat_y = if is_top { tip_y - cat_h - 2.0 } else { tip_y + 2.0 };
        let cp = rounded_rect_path(cat_x, cat_y, cat_w, cat_h, 5.0);
        shape = shape.fill_path(&cp, t.card.alpha(op));
        shape = shape.stroke_path(
            &cp,
            if is_sel { 2.0 } else { 1.25 },
            LineCap::Round,
            rib_col.alpha(op),
        );
        overlays.push(pinned_text(
            cat_x + 4.0,
            cat_y + 3.0,
            cat_w - 8.0,
            cat_h - 6.0,
            cat.label.as_str(),
            sans_style(LABEL_PX, 16.0, weight::SEMIBOLD),
            t.foreground,
            Align::Center,
            op,
            format!("{key}-fb-cat-{ci}"),
        ));
        overlays.push(unit_hit_target(
            cat_x,
            cat_y,
            cat_w,
            cat_h,
            key,
            &cat.id,
            Some(&cat.label),
            format!("{key}-fb-hit-{ci}"),
        ));

        // Horizontal sub-cause ticks (up to FB_MAX_ITEMS)
        let shown = cat.causes.len().min(FB_MAX_ITEMS);
        let overflow = cat.causes.len().saturating_sub(shown);
        for (ki, cause) in cat.causes.iter().take(shown).enumerate() {
            let dy = FB_TICK_START + ki as f32 * FB_TICK_STEP;
            let ty = spine_y + sign * dy;
            let rx = anchor_x - dy * lean;
            let tx = rx - FB_TICK;
            shape = shape.line([tx, ty], [rx, ty], 1.1, LineCap::Round, t.border_strong.alpha(op));

            let lbl_w = (text_width(cause, SUB_PX, false) + 6.0).min(126.0);
            overlays.push(pinned_text(
                tx - lbl_w - 4.0,
                ty - 8.0,
                lbl_w,
                16.0,
                cause.as_str(),
                sans_style(SUB_PX, 15.0, weight::NORMAL),
                t.foreground,
                Align::End,
                op,
                format!("{key}-fb-c-{ci}-{ki}"),
            ));
        }
        if overflow > 0 {
            let dy = FB_TICK_START + shown as f32 * FB_TICK_STEP;
            let ty = spine_y + sign * dy;
            let rx = anchor_x - dy * lean;
            let tx = rx - FB_TICK * 0.6;
            overlays.push(pinned_text(
                tx - 54.0,
                ty - 8.0,
                50.0,
                16.0,
                format!("+{overflow} more"),
                sans_style(TAG_PX, 14.0, weight::NORMAL),
                t.muted_foreground,
                Align::End,
                op,
                format!("{key}-fb-ov-{ci}"),
            ));
        }
    }

    let stage = diagram_stage(width, height, shape, overlays, key, "fishbone");
    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root.child(stage)
}

// ---------------------------------------------------------------------------
// 5. Swimlane (`diagrams/Swimlane.tsx`) — partitioned cross-lane process flow
// ---------------------------------------------------------------------------

const SWIM_HEAD: f32 = 28.0;
const SWIM_BAND_PAD: f32 = 16.0;

#[derive(Clone, Debug)]
struct SwimLaneDef {
    id: String,
    label: String,
}

#[derive(Clone, Debug)]
struct SwimStep {
    id: String,
    lane: String,
    lane_idx: usize,
    label: String,
    sub: Option<String>,
    kind: String, // "step" | "decision" | "start" | "end" | "data"
    state: UnitState,
    w: f32,
    h: f32,
    lines: Vec<String>,
}

#[derive(Clone, Debug)]
struct SwimEdge {
    id: String,
    from: String,
    to: String,
    label: Option<String>,
}

fn render_swimlane(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let raw_lanes = array_field(props, "lanes");
    let raw_steps = array_field(props, "steps");
    if raw_lanes.is_empty() && raw_steps.is_empty() {
        return empty_state("Empty swimlane diagram", t, key);
    }
    let title = str_field(props, "title");
    let dir = Direction::parse(str_field(props, "direction"), Direction::Lr);

    let mut lanes: Vec<SwimLaneDef> = Vec::new();
    let mut lane_idx_map: BTreeMap<String, usize> = BTreeMap::new();
    for (i, item) in raw_lanes.iter().enumerate() {
        let (id, label) = if let Some(bare) = item.as_str() {
            (bare.to_owned(), bare.to_owned())
        } else {
            let id = str_field(item, "id")
                .or_else(|| str_field(item, "label"))
                .map(str::to_owned)
                .unwrap_or_else(|| format!("lane-{i}"));
            let label = str_field(item, "label").unwrap_or(&id).to_owned();
            (id, label)
        };
        if !lane_idx_map.contains_key(&id) {
            lane_idx_map.insert(id.clone(), lanes.len());
            lanes.push(SwimLaneDef { id, label });
        }
    }

    let mut steps: Vec<SwimStep> = Vec::new();
    let mut seen_steps = BTreeSet::new();
    for (i, item) in raw_steps.iter().enumerate() {
        let id = str_field(item, "id")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("st-{i}"));
        if !seen_steps.insert(id.clone()) {
            continue;
        }
        let lane = str_field(item, "lane").unwrap_or("default").to_owned();
        let lane_idx = if let Some(&idx) = lane_idx_map.get(&lane) {
            idx
        } else {
            let idx = lanes.len();
            lane_idx_map.insert(lane.clone(), idx);
            lanes.push(SwimLaneDef {
                id: lane.clone(),
                label: lane.clone(),
            });
            idx
        };
        let label = str_field(item, "label").unwrap_or(&id).to_owned();
        let sub = str_field(item, "sub").map(str::to_owned);
        let kind = str_field(item, "kind").unwrap_or("step").to_owned();
        let state = UnitState::parse(str_field(item, "state"));

        let lines = wrap_lines(&label, 20);
        let max_lw = lines
            .iter()
            .map(|l| text_width(l, FONT_PX, false))
            .fold(0.0f32, f32::max);
        let sub_w = sub.as_deref().map(|s| text_width(s, SUB_PX, true)).unwrap_or(0.0);
        let mut w = (max_lw.max(sub_w) + PAD_X * 2.0).max(80.0);
        let mut h = (lines.len() as f32 * LINE_PX
            + if sub.is_some() { SUB_PX + 3.0 } else { 0.0 }
            + 16.0)
            .max(34.0);
        if kind == "decision" {
            w += 14.0;
            h += 6.0;
        }
        steps.push(SwimStep {
            id,
            lane,
            lane_idx,
            label,
            sub,
            kind,
            state,
            w: w.ceil(),
            h: h.ceil(),
            lines,
        });
    }

    if steps.is_empty() {
        return empty_state("No steps in swimlane", t, key);
    }

    let mut edges: Vec<SwimEdge> = Vec::new();
    for (i, item) in array_field(props, "edges")
        .iter()
        .chain(array_field(props, "flows").iter())
        .enumerate()
    {
        let (Some(from), Some(to)) = (str_field(item, "from"), str_field(item, "to")) else {
            continue;
        };
        edges.push(SwimEdge {
            id: format!("se{i}:{from}->{to}"),
            from: from.to_owned(),
            to: to.to_owned(),
            label: str_field(item, "label").map(str::to_owned),
        });
    }

    let head_size = match dir {
        Direction::Lr => lanes
            .iter()
            .map(|l| text_width(&l.label, LABEL_PX, false) + 20.0)
            .fold(96.0f32, f32::max)
            .min(148.0),
        Direction::Tb => SWIM_HEAD,
    };

    let nodes_in: Vec<LayoutNodeIn> = steps
        .iter()
        .map(|st| LayoutNodeIn {
            id: st.id.clone(),
            w: st.w,
            h: st.h,
            group: None,
            partition: Some(st.lane_idx),
            ports: Vec::new(),
        })
        .collect();
    let edges_in: Vec<LayoutEdgeIn> = edges
        .iter()
        .map(|e| LayoutEdgeIn {
            id: e.id.clone(),
            from: e.from.clone(),
            to: e.to.clone(),
            from_port: None,
            to_port: None,
        })
        .collect();

    let layout = layout_sugiyama(
        &nodes_in,
        &[],
        &edges_in,
        dir,
        BETWEEN_LAYERS,
        NODE_NODE,
        Some(lanes.len()),
        head_size,
        SWIM_BAND_PAD,
    );

    let active = active_unit(s, key);
    let mut lit_steps = BTreeSet::new();
    let mut lit_edges = BTreeSet::new();
    if let Some(sel) = active {
        if steps.iter().any(|x| x.id == sel) {
            lit_steps.insert(sel.to_owned());
            for e in &edges {
                if e.from == sel || e.to == sel {
                    lit_edges.insert(e.id.clone());
                    lit_steps.insert(e.from.clone());
                    lit_steps.insert(e.to.clone());
                }
            }
        }
    }
    let has_focus = !lit_steps.is_empty();

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // 1. Alternating lane bands & headers
    for (pi, band) in layout.partitions.iter().enumerate() {
        let bg = if pi % 2 == 0 {
            t.card
        } else {
            t.muted.alpha(0.25)
        };
        shape = shape.rect([band.x, band.y, band.w, band.h], bg);
        let border_p = rounded_rect_path(band.x, band.y, band.w, band.h, 0.0);
        shape = shape.stroke_path(&border_p, 1.0, LineCap::Butt, t.border);

        let lane_lbl = lanes
            .get(band.partition)
            .map(|l| l.label.as_str())
            .unwrap_or("");
        match dir {
            Direction::Lr => {
                // Left vertical header cell
                shape = shape.rect([band.x, band.y, head_size, band.h], t.muted.alpha(0.45));
                shape = shape.line(
                    [band.x + head_size, band.y],
                    [band.x + head_size, band.y + band.h],
                    1.0,
                    LineCap::Butt,
                    t.border,
                );
                overlays.push(pinned_text(
                    band.x + 8.0,
                    band.y + 4.0,
                    head_size - 16.0,
                    band.h - 8.0,
                    lane_lbl,
                    sans_style(LABEL_PX, 16.0, weight::SEMIBOLD),
                    t.foreground,
                    Align::Start,
                    1.0,
                    format!("{key}-sw-lh-{pi}"),
                ));
            }
            Direction::Tb => {
                // Top horizontal header cell
                shape = shape.rect([band.x, band.y, band.w, head_size], t.muted.alpha(0.45));
                shape = shape.line(
                    [band.x, band.y + head_size],
                    [band.x + band.w, band.y + head_size],
                    1.0,
                    LineCap::Butt,
                    t.border,
                );
                overlays.push(pinned_text(
                    band.x + 8.0,
                    band.y + 4.0,
                    band.w - 16.0,
                    head_size - 8.0,
                    lane_lbl,
                    sans_style(LABEL_PX, 16.0, weight::SEMIBOLD),
                    t.foreground,
                    Align::Center,
                    1.0,
                    format!("{key}-sw-lh-{pi}"),
                ));
            }
        }
    }

    // 2. Cross-lane orthogonal connectors
    let edge_map: BTreeMap<&str, &SwimEdge> = edges.iter().map(|e| (e.id.as_str(), e)).collect();
    for (ei, re) in layout.edges.iter().enumerate() {
        let Some(em) = edge_map.get(re.id.as_str()) else {
            continue;
        };
        let is_lit = !has_focus || lit_edges.contains(&re.id);
        let op = if is_lit { 1.0 } else { 0.22 };
        let col = if active.is_some() && lit_edges.contains(&re.id) {
            t.fg_accent
        } else {
            t.muted_foreground
        };
        let sw = if active.is_some() && lit_edges.contains(&re.id) { 1.75 } else { 1.25 };
        let path = rounded_polyline_path(&re.points, CORNER_R);
        shape = shape.stroke_path(&path, sw, LineCap::Round, col.alpha(col.a * op));

        if re.points.len() >= 2 {
            let n = re.points.len();
            let ah = arrowhead_closed(re.points[n - 1], re.points[n - 2], 7.0, 3.8);
            shape = shape.fill_path(&ah, col.alpha(col.a * op));
            if let Some(lbl) = &em.label {
                let (mid, norm) = polyline_midpoint(&re.points);
                overlays.push(masked_label_el(
                    mid[0] + norm[0] * 8.0,
                    mid[1] + norm[1] * 8.0,
                    lbl,
                    if is_lit { t.foreground } else { t.muted_foreground },
                    t.card,
                    TAG_PX,
                    false,
                    op,
                    format!("{key}-sw-el-{ei}"),
                ));
            }
        }
    }

    // 3. Step shapes
    for (si, st) in steps.iter().enumerate() {
        let Some(pn) = layout.nodes.get(&st.id) else {
            continue;
        };
        let is_sel = active == Some(st.id.as_str());
        let is_lit = !has_focus || lit_steps.contains(&st.id);
        let mut p = unit_paint(st.state, t, false);
        if is_sel {
            p.stroke = t.fg_accent;
            p.width = 2.0;
        }
        let op = p.opacity * if is_lit { 1.0 } else { 0.25 };
        let shape_kind = match st.kind.as_str() {
            "decision" => "diamond",
            "start" | "end" => "pill",
            "data" => "parallelogram",
            _ => "rounded",
        };
        shape = draw_node_shape(shape, shape_kind, pn.x, pn.y, pn.w, pn.h, p.fill, p.stroke, p.width, op);

        let text_h = st.lines.len() as f32 * LINE_PX + if st.sub.is_some() { SUB_PX + 2.0 } else { 0.0 };
        let y0 = pn.y + (pn.h - text_h) * 0.5;
        for (li, line) in st.lines.iter().enumerate() {
            overlays.push(pinned_text(
                pn.x + 8.0,
                y0 + li as f32 * LINE_PX,
                (pn.w - 16.0).max(16.0),
                LINE_PX,
                line.as_str(),
                sans_style(FONT_PX, LINE_PX, weight::MEDIUM),
                t.foreground,
                Align::Center,
                op,
                format!("{key}-sw-sl-{si}-{li}"),
            ));
        }
        if let Some(sub) = &st.sub {
            overlays.push(pinned_text(
                pn.x + 8.0,
                y0 + st.lines.len() as f32 * LINE_PX + 2.0,
                (pn.w - 16.0).max(16.0),
                SUB_PX + 2.0,
                sub.as_str(),
                mono_style(SUB_PX, SUB_PX + 2.0, weight::NORMAL),
                t.muted_foreground,
                Align::Center,
                op,
                format!("{key}-sw-ss-{si}"),
            ));
        }
        overlays.push(unit_hit_target(
            pn.x,
            pn.y,
            pn.w,
            pn.h,
            key,
            &st.id,
            Some(&st.label),
            format!("{key}-sw-hit-{si}"),
        ));
    }

    let stage = diagram_stage(layout.width, layout.height, shape, overlays, key, "swimlane");
    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root.child(stage)
}
