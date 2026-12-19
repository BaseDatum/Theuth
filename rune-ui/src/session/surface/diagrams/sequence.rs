//! Sequence diagram (lifelines, activation bars, sync/async/return messages, alt/loop/opt/par frames).
//! Lane: `session-surface-diagrams-graphs`.
//! React source: `crates/desktop/ui/src/components/chat/surface/Sequence.tsx`.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

use rune::{Align, Cx, El, LineCap, Path, Shape, col};

use crate::app::State;
use crate::theme::{Tok, tok, weight};

use super::graph::{
    CORNER_R, FONT_PX, LABEL_PX, LINE_PX, SUB_PX, TAG_PX, UnitState, active_unit, array_field,
    arrowhead_closed, arrowhead_open, circle_path, dashed_style, diagram_stage, diagram_title,
    empty_state, masked_label_el, mono_style, pinned_text, rounded_polyline_path,
    rounded_rect_path, sans_style, solid_style, str_field, text_width, unit_hit_target,
};

// ---------------------------------------------------------------------------
// Public frozen seam
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, props: &serde_json::Value, key: &str) -> El {
    let t = tok(cx);
    render_sequence(s, t, props, key)
}

// ---------------------------------------------------------------------------
// Exact constants from `Sequence.tsx`
// ---------------------------------------------------------------------------

const LANE: f32 = 176.0;
const FIRST: f32 = 112.0;
const GAP: f32 = 76.0;
const HEAD_W: f32 = 140.0;
const HEAD_H: f32 = 32.0;
const M: f32 = 12.0;
const LOOP_W: f32 = 40.0;
const LOOP_H: f32 = 28.0;
const ACT_W: f32 = 8.0;
const SENDER_R: f32 = 5.5;
const FRAG_TAB_H: f32 = 20.0;

#[derive(Clone, Debug)]
struct Actor {
    id: String,
    label: String,
    kind: Option<String>,
}

#[derive(Clone, Debug)]
struct Step {
    index: usize,
    from: String,
    to: String,
    label: String,
    kind: String, // "call" | "return" | "async"
    note: Option<String>,
    state: UnitState,
}

#[derive(Clone, Debug)]
struct Fragment {
    kind: String, // "alt" | "opt" | "loop" | "par"
    label: String,
    from: usize,
    to: usize,
    else_at: Option<usize>,
    else_label: Option<String>,
}

#[derive(Clone, Debug)]
struct Activation {
    actor: String,
    y_start: f32,
    y_end: f32,
    depth: usize,
}

fn parse_usize(v: &serde_json::Value, key: &str) -> Option<usize> {
    v.get(key).and_then(|x| x.as_u64()).map(|n| n as usize)
}

fn render_sequence(s: &State, t: &Tok, props: &serde_json::Value, key: &str) -> El {
    let title = str_field(props, "title");

    // Parse actors (support objects or bare strings, and infer any referenced in steps)
    let mut actors: Vec<Actor> = Vec::new();
    let mut actor_idx: BTreeMap<String, usize> = BTreeMap::new();
    for item in array_field(props, "actors") {
        let (id, label, kind) = if let Some(bare) = item.as_str() {
            (bare.to_owned(), bare.to_owned(), None)
        } else {
            let Some(id) = str_field(item, "id").or_else(|| str_field(item, "label")) else {
                continue;
            };
            let label = str_field(item, "label").unwrap_or(id).to_owned();
            let kind = str_field(item, "kind").map(str::to_owned);
            (id.to_owned(), label, kind)
        };
        if !actor_idx.contains_key(&id) {
            actor_idx.insert(id.clone(), actors.len());
            actors.push(Actor { id, label, kind });
        }
    }

    let mut steps: Vec<Step> = Vec::new();
    for (idx, item) in array_field(props, "steps").iter().enumerate() {
        let (Some(from), Some(to)) = (str_field(item, "from"), str_field(item, "to")) else {
            continue;
        };
        for aid in [from, to] {
            if !actor_idx.contains_key(aid) {
                actor_idx.insert(aid.to_owned(), actors.len());
                actors.push(Actor {
                    id: aid.to_owned(),
                    label: aid.to_owned(),
                    kind: None,
                });
            }
        }
        let label = str_field(item, "label").unwrap_or("").to_owned();
        let kind = str_field(item, "kind").unwrap_or("call").to_owned();
        let note = str_field(item, "note").map(str::to_owned);
        let state = UnitState::parse(str_field(item, "state"));
        steps.push(Step {
            index: idx,
            from: from.to_owned(),
            to: to.to_owned(),
            label,
            kind,
            note,
            state,
        });
    }

    if actors.is_empty() {
        return empty_state("Empty sequence diagram", t, key);
    }

    let mut fragments: Vec<Fragment> = Vec::new();
    for item in array_field(props, "fragments") {
        let kind = str_field(item, "kind").unwrap_or("alt").to_owned();
        let label = str_field(item, "label").unwrap_or("").to_owned();
        let from = parse_usize(item, "from").unwrap_or(0);
        let to = parse_usize(item, "to").unwrap_or(from);
        let else_at = parse_usize(item, "else_at").or_else(|| parse_usize(item, "elseAt"));
        let else_label = str_field(item, "else_label")
            .or_else(|| str_field(item, "elseLabel"))
            .map(str::to_owned);
        fragments.push(Fragment {
            kind,
            label,
            from,
            to,
            else_at,
            else_label,
        });
    }

    // Compute x center for each actor
    let lane_x = |i: usize| FIRST + i as f32 * LANE;

    // Compute vertical y positions for each step, adding breathing room for fragment headers & self-loops
    let head_y = M;
    let first_step_y = head_y + HEAD_H + 46.0;
    let mut step_y: Vec<f32> = Vec::with_capacity(steps.len());
    let mut y_cursor = first_step_y;
    for (si, st) in steps.iter().enumerate() {
        // Extra top space when a fragment starts on this step or an else divider sits before it
        let starts_frag = fragments.iter().any(|f| f.from == si);
        let is_else = fragments.iter().any(|f| f.else_at == Some(si));
        if si > 0 {
            if starts_frag {
                y_cursor += 24.0;
            } else if is_else {
                y_cursor += 18.0;
            }
        } else if starts_frag {
            y_cursor += 18.0;
        }
        step_y.push(y_cursor);
        let mut advance = GAP;
        if st.from == st.to {
            advance = advance.max(LOOP_H + 44.0);
        }
        if st.note.is_some() {
            advance += 16.0;
        }
        if fragments.iter().any(|f| f.to == si) {
            advance += 14.0;
        }
        y_cursor += advance;
    }

    let lifeline_top = head_y + HEAD_H;
    let lifeline_bot = if steps.is_empty() {
        lifeline_top + 64.0
    } else {
        y_cursor - 20.0
    };

    // Derive LIFO activation boxes from call / return pairs
    let mut open_stacks: BTreeMap<String, Vec<(f32, usize)>> = BTreeMap::new();
    let mut activations: Vec<Activation> = Vec::new();
    for (si, st) in steps.iter().enumerate() {
        let y = step_y[si];
        if st.from == st.to {
            let depth = open_stacks.get(&st.to).map(Vec::len).unwrap_or(0);
            activations.push(Activation {
                actor: st.to.clone(),
                y_start: y,
                y_end: y + LOOP_H,
                depth,
            });
        } else if st.kind == "call" {
            let stack = open_stacks.entry(st.to.clone()).or_default();
            let depth = stack.len();
            stack.push((y, depth));
        } else if st.kind == "return" {
            if let Some(stack) = open_stacks.get_mut(&st.from) {
                if let Some((y_start, depth)) = stack.pop() {
                    activations.push(Activation {
                        actor: st.from.clone(),
                        y_start,
                        y_end: y,
                        depth,
                    });
                }
            }
        }
    }
    // Close any remaining open activations cleanly at the last step touching that actor
    for (actor, stack) in open_stacks {
        let last_y = steps
            .iter()
            .enumerate()
            .rev()
            .find(|(_, st)| st.from == actor || st.to == actor)
            .map(|(si, st)| step_y[si] + if st.from == st.to { LOOP_H } else { 14.0 })
            .unwrap_or(lifeline_bot - 12.0);
        for (y_start, depth) in stack {
            activations.push(Activation {
                actor: actor.clone(),
                y_start,
                y_end: last_y.max(y_start + 18.0),
                depth,
            });
        }
    }

    // Determine canvas width (accounting for rightmost self-loop label)
    let mut width = (FIRST * 2.0 + (actors.len().saturating_sub(1) as f32) * LANE).max(HEAD_W + M * 2.0);
    for st in &steps {
        if st.from == st.to {
            if let Some(&ai) = actor_idx.get(&st.from) {
                let x = lane_x(ai);
                let needed = x + LOOP_W + 14.0 + text_width(&st.label, LABEL_PX, false) + M * 2.0;
                if needed > width {
                    width = needed;
                }
            }
        }
    }
    let height = (lifeline_bot + M * 2.0).ceil();
    let width = width.ceil();

    // Active highlight computation (click step or actor)
    let active = active_unit(s, key);
    let mut lit_steps: BTreeSet<usize> = BTreeSet::new();
    let mut lit_actors: BTreeSet<String> = BTreeSet::new();
    if let Some(sel) = active {
        if let Some(rest) = sel.strip_prefix("step:") {
            if let Ok(si) = rest.parse::<usize>() {
                if let Some(st) = steps.get(si) {
                    lit_steps.insert(si);
                    lit_actors.insert(st.from.clone());
                    lit_actors.insert(st.to.clone());
                }
            }
        } else if let Some(aid) = sel.strip_prefix("actor:") {
            if actor_idx.contains_key(aid) {
                lit_actors.insert(aid.to_owned());
                for (si, st) in steps.iter().enumerate() {
                    if st.from == aid || st.to == aid {
                        lit_steps.insert(si);
                        lit_actors.insert(st.from.clone());
                        lit_actors.insert(st.to.clone());
                    }
                }
            }
        }
    }
    let has_focus = !lit_steps.is_empty() || !lit_actors.is_empty();

    let mut shape = Shape::new();
    let mut overlays: Vec<El> = Vec::new();

    // 1. Vertical dashed lifelines
    let dash_life = dashed_style(&[4.0, 4.0]);
    for (ai, actor) in actors.iter().enumerate() {
        let x = lane_x(ai);
        let is_lit = !has_focus || lit_actors.contains(&actor.id);
        let op = if is_lit { 1.0 } else { 0.3 };
        let lp = Path::new()
            .move_to([x, lifeline_top])
            .line_to([x, lifeline_bot]);
        shape = shape.stroke_path_styled(&lp, 1.0, &dash_life, t.border_strong.alpha(op));
    }

    // 2. Fragment frames (`alt` / `opt` / `loop` / `par`)
    for (fi, frag) in fragments.iter().enumerate() {
        if steps.is_empty() {
            continue;
        }
        let f_from = frag.from.min(steps.len() - 1);
        let f_to = frag.to.min(steps.len() - 1).max(f_from);
        // Span actors involved in f_from..=f_to (fallback to all actors)
        let mut min_ai = actors.len().saturating_sub(1);
        let mut max_ai = 0usize;
        let mut found_any = false;
        for st in &steps[f_from..=f_to] {
            if let Some(&a) = actor_idx.get(&st.from) {
                min_ai = min_ai.min(a);
                max_ai = max_ai.max(a);
                found_any = true;
            }
            if let Some(&b) = actor_idx.get(&st.to) {
                min_ai = min_ai.min(b);
                max_ai = max_ai.max(b);
                found_any = true;
            }
        }
        if !found_any {
            min_ai = 0;
            max_ai = actors.len().saturating_sub(1);
        }

        let fx0 = (lane_x(min_ai) - HEAD_W * 0.5 - 12.0).max(M);
        let fx1 = (lane_x(max_ai) + HEAD_W * 0.5 + 12.0).min(width - M);
        let fy0 = step_y[f_from] - 32.0;
        let last_extra = if steps[f_to].from == steps[f_to].to {
            LOOP_H + 18.0
        } else {
            24.0
        };
        let fy1 = step_y[f_to] + last_extra;
        let fw = (fx1 - fx0).max(80.0);
        let fh = (fy1 - fy0).max(40.0);

        let fbox = rounded_rect_path(fx0, fy0, fw, fh, 6.0);
        shape = shape.fill_path(&fbox, t.muted.alpha(0.14));
        shape = shape.stroke_path(&fbox, 1.0, LineCap::Round, t.border_strong);

        // Pentagon/tab header in top-left corner (`ALT`, `LOOP`, `OPT`, `PAR`)
        let tag_upper = frag.kind.to_ascii_uppercase();
        let tab_w = (text_width(&tag_upper, TAG_PX, true) + 18.0).max(40.0);
        let tab = Path::new().polygon([
            [fx0, fy0],
            [fx0 + tab_w, fy0],
            [fx0 + tab_w, fy0 + FRAG_TAB_H - 5.0],
            [fx0 + tab_w - 6.0, fy0 + FRAG_TAB_H],
            [fx0, fy0 + FRAG_TAB_H],
        ]);
        shape = shape.fill_path(&tab, t.muted.alpha(0.65));
        shape = shape.stroke_path(&tab, 1.0, LineCap::Round, t.border_strong);

        overlays.push(pinned_text(
            fx0 + 6.0,
            fy0 + 2.0,
            tab_w - 12.0,
            FRAG_TAB_H - 4.0,
            tag_upper,
            mono_style(TAG_PX, 14.0, weight::BOLD),
            t.foreground,
            Align::Start,
            1.0,
            format!("{key}-frag-tag-{fi}"),
        ));

        if !frag.label.is_empty() {
            overlays.push(pinned_text(
                fx0 + tab_w + 8.0,
                fy0 + 2.0,
                (fw - tab_w - 16.0).max(24.0),
                FRAG_TAB_H - 4.0,
                format!("[{}]", frag.label),
                sans_style(SUB_PX, 15.0, weight::MEDIUM),
                t.muted_foreground,
                Align::Start,
                1.0,
                format!("{key}-frag-lbl-{fi}"),
            ));
        }

        // Optional `[else]` divider line
        if let Some(ea) = frag.else_at {
            if ea > f_from && ea <= f_to {
                let ey = (step_y[ea - 1] + step_y[ea]) * 0.5;
                let ep = Path::new().move_to([fx0, ey]).line_to([fx0 + fw, ey]);
                shape = shape.stroke_path_styled(&ep, 1.0, &dashed_style(&[5.0, 4.0]), t.border_strong);
                let elbl = frag
                    .else_label
                    .as_deref()
                    .map(|l| format!("[{l}]"))
                    .unwrap_or_else(|| "[else]".to_owned());
                overlays.push(pinned_text(
                    fx0 + 8.0,
                    ey + 3.0,
                    (fw - 16.0).max(24.0),
                    15.0,
                    elbl,
                    sans_style(TAG_PX, 14.0, weight::MEDIUM),
                    t.muted_foreground,
                    Align::Start,
                    1.0,
                    format!("{key}-frag-else-{fi}"),
                ));
            }
        }
    }

    // 3. Activation bars on lifelines
    for act in &activations {
        let Some(&ai) = actor_idx.get(&act.actor) else {
            continue;
        };
        let is_lit = !has_focus || lit_actors.contains(&act.actor);
        let op = if is_lit { 1.0 } else { 0.3 };
        let cx = lane_x(ai) + act.depth as f32 * 4.0;
        let ax = cx - ACT_W * 0.5;
        let ah = (act.y_end - act.y_start).max(12.0);
        let ap = rounded_rect_path(ax, act.y_start, ACT_W, ah, 2.0);
        shape = shape.fill_path(&ap, t.card.alpha(op));
        shape = shape.stroke_path(&ap, 1.25, LineCap::Round, t.border_strong.alpha(op));
    }

    // 4. Actor header boxes
    for (ai, actor) in actors.iter().enumerate() {
        let cx = lane_x(ai);
        let x = cx - HEAD_W * 0.5;
        let is_sel = active == Some(format!("actor:{}", actor.id).as_str());
        let is_lit = !has_focus || lit_actors.contains(&actor.id);
        let op = if is_lit { 1.0 } else { 0.32 };
        let stroke = if is_sel { t.fg_accent } else { t.border_strong };
        let fill = if is_sel { t.fg_accent.alpha(0.10) } else { t.card };
        let sw = if is_sel { 2.0 } else { 1.25 };

        let box_p = rounded_rect_path(x, head_y, HEAD_W, HEAD_H, 6.0);
        shape = shape.fill_path(&box_p, fill.alpha(fill.a * op));
        shape = shape.stroke_path(&box_p, sw, LineCap::Round, stroke.alpha(stroke.a * op));

        overlays.push(pinned_text(
            x + 8.0,
            head_y + 4.0,
            HEAD_W - 16.0,
            HEAD_H - 8.0,
            actor.label.as_str(),
            sans_style(FONT_PX, LINE_PX, weight::SEMIBOLD),
            t.foreground,
            Align::Center,
            op,
            format!("{key}-act-l-{ai}"),
        ));

        overlays.push(unit_hit_target(
            x,
            head_y,
            HEAD_W,
            HEAD_H,
            key,
            &format!("actor:{}", actor.id),
            Some(&actor.label),
            format!("{key}-act-hit-{ai}"),
        ));
    }

    // 5. Message arrows, self-loops, step labels, and notes
    for (si, st) in steps.iter().enumerate() {
        let (Some(&from_i), Some(&to_i)) = (actor_idx.get(&st.from), actor_idx.get(&st.to)) else {
            continue;
        };
        let y = step_y[si];
        let x0 = lane_x(from_i);
        let x1 = lane_x(to_i);

        let is_sel = active == Some(format!("step:{si}").as_str());
        let is_lit = !has_focus || lit_steps.contains(&si);
        let op = if is_lit { 1.0 } else { 0.25 };

        let col = if is_sel {
            t.fg_accent
        } else {
            match st.state {
                UnitState::Active => t.fg_accent,
                UnitState::Done => t.status_success_fg,
                UnitState::Danger => t.status_danger_fg,
                UnitState::Muted => t.muted_foreground,
                UnitState::Default => {
                    if st.kind == "return" {
                        t.muted_foreground
                    } else {
                        t.foreground
                    }
                }
            }
        };
        let sw = if is_sel || st.state == UnitState::Active { 1.8 } else { 1.35 };
        let stroke_st = if st.kind == "return" {
            dashed_style(&[6.0, 4.0])
        } else {
            solid_style()
        };

        // Sender origin dot (`r = 5.5` from `Sequence.tsx`)
        let dot = circle_path(x0, y, SENDER_R);
        shape = shape.fill_path(&dot, t.card.alpha(op));
        shape = shape.stroke_path(&dot, 1.5, LineCap::Round, col.alpha(col.a * op));

        if from_i == to_i {
            // Self-message loop
            let pts = [
                [x0 + SENDER_R, y],
                [x0 + LOOP_W, y],
                [x0 + LOOP_W, y + LOOP_H],
                [x0 + ACT_W * 0.5 + 1.0, y + LOOP_H],
            ];
            let lp = rounded_polyline_path(&pts, CORNER_R);
            shape = shape.stroke_path_styled(&lp, sw, &stroke_st, col.alpha(col.a * op));
            if st.kind == "async" {
                let ah = arrowhead_open(pts[3], pts[2], 7.0, 4.0);
                shape = shape.stroke_path(&ah, sw, LineCap::Round, col.alpha(col.a * op));
            } else {
                let ah = arrowhead_closed(pts[3], pts[2], 7.0, 3.8);
                shape = shape.fill_path(&ah, col.alpha(col.a * op));
            }

            if !st.label.is_empty() {
                let lx = x0 + LOOP_W + 8.0;
                overlays.push(pinned_text(
                    lx,
                    y + (LOOP_H - 18.0) * 0.5,
                    (width - lx - M).max(40.0),
                    18.0,
                    st.label.as_str(),
                    sans_style(LABEL_PX, 16.0, weight::MEDIUM),
                    t.foreground,
                    Align::Start,
                    op,
                    format!("{key}-st-lbl-{si}"),
                ));
            }

            overlays.push(unit_hit_target(
                x0 - 8.0,
                y - 10.0,
                LOOP_W + 140.0,
                LOOP_H + 20.0,
                key,
                &format!("step:{si}"),
                Some(&st.label),
                format!("{key}-st-hit-{si}"),
            ));
        } else {
            let dir_sign = if x1 > x0 { 1.0 } else { -1.0 };
            let start_x = x0 + dir_sign * SENDER_R;
            let end_x = x1 - dir_sign * (ACT_W * 0.5 + 1.0);
            let p = Path::new().move_to([start_x, y]).line_to([end_x, y]);
            shape = shape.stroke_path_styled(&p, sw, &stroke_st, col.alpha(col.a * op));

            if st.kind == "async" {
                let ah = arrowhead_open([end_x, y], [start_x, y], 8.0, 4.5);
                shape = shape.stroke_path(&ah, sw, LineCap::Round, col.alpha(col.a * op));
            } else {
                let ah = arrowhead_closed([end_x, y], [start_x, y], 7.5, 4.0);
                shape = shape.fill_path(&ah, col.alpha(col.a * op));
            }

            let mid_x = (x0 + x1) * 0.5;
            if !st.label.is_empty() {
                overlays.push(masked_label_el(
                    mid_x,
                    y - 13.0,
                    &st.label,
                    if is_sel { t.fg_accent } else { t.foreground },
                    t.card,
                    LABEL_PX,
                    false,
                    op,
                    format!("{key}-st-lbl-{si}"),
                ));
            }

            if let Some(note) = &st.note {
                overlays.push(masked_label_el(
                    mid_x,
                    y + 15.0,
                    note,
                    t.muted_foreground,
                    t.card,
                    SUB_PX,
                    false,
                    op,
                    format!("{key}-st-note-{si}"),
                ));
            }

            let hit_x0 = x0.min(x1);
            let hit_w = (x1 - x0).abs().max(24.0);
            let tip = match &st.note {
                Some(n) => format!("{} ({})", st.label, n),
                None => st.label.clone(),
            };
            overlays.push(unit_hit_target(
                hit_x0,
                y - 22.0,
                hit_w,
                40.0,
                key,
                &format!("step:{si}"),
                Some(&tip),
                format!("{key}-st-hit-{si}"),
            ));
        }
    }

    let stage = diagram_stage(width, height, shape, overlays, key, "seq");
    let mut root = col().key(format!("{key}-root")).gap(4.0);
    if let Some(ttl) = title {
        root = root.child(diagram_title(ttl, t, key));
    }
    root.child(stage)
}
