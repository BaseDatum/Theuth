//! Interactive WidgetRenderer and `AnswerWidgetRender` RPC responder.
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/widgets/{types,WidgetRenderer,widget-render-client}.*`.

#![allow(dead_code, unused_variables)]

use std::f32::consts::PI;

use rune::{
    Color, Cursor, Cx, El, LineCap, Path, Shape, TextStyle, Tx, canvas, col, el, hairline, row,
    spacer, text,
};
use serde_json::Value;

use crate::app::State;
use crate::icons;
use crate::session::surface::parse::{json_value_hash, str_hash};
use crate::theme::{Tok, font, tok};
use crate::wire::methods::{AnswerWidgetRender, DeckInteract};
use crate::wire::types::{
    ButtonIntent, Client, DateStyle, ItemsOrBind, ListItem, NumberOrBind, StackAlign, StackDir,
    TextStyle as WidgetTextStyle, Tone, Trend, ValuesOrBind, WidgetDataSource, WidgetFamily,
    WidgetRenderAnswer, WidgetRenderRequested, WidgetSnapshot, WidgetSpec, WidgetsNode,
};

const MAX_WIDGET_DEPTH: usize = 24;

/// iOS / iPadOS WidgetKit family frame dimensions `(width, height, corner_radius)`
/// matching `WIDGET_FAMILY_SIZE` in `widgets/types.ts`.
pub fn widget_family_size(family: WidgetFamily) -> (f32, f32, f32) {
    match family {
        WidgetFamily::Small => (170.0, 170.0, 22.0),
        WidgetFamily::Medium => (364.0, 170.0, 22.0),
        WidgetFamily::Large => (364.0, 382.0, 22.0),
        WidgetFamily::ExtraLarge => (748.0, 382.0, 24.0),
        WidgetFamily::AccessoryCircular => (76.0, 76.0, 38.0),
        WidgetFamily::AccessoryRectangular => (172.0, 76.0, 14.0),
        WidgetFamily::AccessoryInline => (240.0, 28.0, 14.0),
    }
}

/// Human-readable family label matching `WIDGET_FAMILY_LABEL` in `widgets/types.ts`.
pub fn widget_family_label(family: WidgetFamily) -> &'static str {
    match family {
        WidgetFamily::Small => "Small",
        WidgetFamily::Medium => "Medium",
        WidgetFamily::Large => "Large",
        WidgetFamily::ExtraLarge => "Extra Large",
        WidgetFamily::AccessoryCircular => "Circular",
        WidgetFamily::AccessoryRectangular => "Rectangular",
        WidgetFamily::AccessoryInline => "Inline",
    }
}

/// Resolve a dot-separated path (supporting array indices like `"items.0.title"`) inside JSON `data`
/// (ports `widgets/types.ts#resolveDotPath`).
pub fn resolve_dot_path<'a>(data: &'a Value, path: &str) -> Option<&'a Value> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Some(data);
    }
    let mut cur = data;
    for seg in trimmed.split('.') {
        match cur {
            Value::Object(map) => {
                cur = map.get(seg)?;
            }
            Value::Array(arr) => {
                let idx = seg.parse::<usize>().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

/// Interpolate `{{path}}` and `{{path|fallback}}` templates against `data`
/// (ports `widgets/types.ts#resolveTemplate`).
pub fn resolve_template(template: &str, data: &Value) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let expr = after_open[..close].trim();
        let (path, fallback) = match expr.split_once('|') {
            Some((p, fb)) => (p.trim(), Some(fb.trim())),
            None => (expr, None),
        };
        let resolved = resolve_dot_path(data, path).and_then(|v| match v {
            Value::Null => None,
            Value::String(s) if s.is_empty() => None,
            Value::String(s) => Some(s.clone()),
            Value::Bool(b) => Some(b.to_string()),
            Value::Number(n) => Some(n.to_string()),
            other => Some(other.to_string()),
        });
        if let Some(val) = resolved {
            out.push_str(&val);
        } else if let Some(fb) = fallback {
            out.push_str(fb);
        }
        rest = &after_open[close + 2..];
    }
    out.push_str(rest);
    out
}

fn extract_binding_path(s: &str) -> Option<&str> {
    let t = s.trim();
    if t.starts_with("{{") && t.ends_with("}}") {
        let inner = t[2..t.len() - 2].trim();
        let path = inner.split('|').next().unwrap_or(inner).trim();
        Some(path)
    } else {
        None
    }
}

fn resolve_number_or_bind(v: &NumberOrBind, data: &Value) -> f64 {
    match v {
        NumberOrBind::Number(n) => {
            if n.is_finite() {
                *n
            } else {
                0.0
            }
        }
        NumberOrBind::String(s) => {
            if let Some(path) = extract_binding_path(s) {
                if let Some(found) = resolve_dot_path(data, path) {
                    if let Some(n) = found.as_f64() {
                        return if n.is_finite() { n } else { 0.0 };
                    }
                    if let Some(st) = found.as_str() {
                        if let Ok(n) = st.parse::<f64>() {
                            return if n.is_finite() { n } else { 0.0 };
                        }
                    }
                }
            }
            resolve_template(s, data)
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .unwrap_or(0.0)
        }
    }
}

fn resolve_values_or_bind(v: &ValuesOrBind, data: &Value) -> Vec<f64> {
    match v {
        ValuesOrBind::List(nums) => nums.iter().copied().filter(|n| n.is_finite()).collect(),
        ValuesOrBind::String(s) => {
            let path = extract_binding_path(s).unwrap_or(s.trim());
            resolve_dot_path(data, path)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_f64)
                        .filter(|n| n.is_finite())
                        .collect()
                })
                .unwrap_or_default()
        }
    }
}

fn resolve_items_or_bind(v: &ItemsOrBind, data: &Value) -> Vec<ListItem> {
    match v {
        ItemsOrBind::List(items) => items.clone(),
        ItemsOrBind::String(s) => {
            let path = extract_binding_path(s).unwrap_or(s.trim());
            resolve_dot_path(data, path)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|it| {
                            if let Ok(parsed) = serde_json::from_value::<ListItem>(it.clone()) {
                                Some(parsed)
                            } else {
                                it.as_str().map(|txt| ListItem {
                                    title: txt.to_owned(),
                                    detail: None,
                                    tone: None,
                                })
                            }
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
    }
}

// ---------------------------------------------------------------------------
// Frozen public seam: view_widget
// ---------------------------------------------------------------------------

/// Frozen public seam: render an interactive widget from a flexible JSON payload
/// (`WidgetSnapshot`, `{ snapshot, family?, name? }`, `WidgetSpec`/`WidgetSummary`, or raw `WidgetsNode`).
pub fn view_widget(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    spec: &serde_json::Value,
    session_id: &str,
) -> El {
    let dark = cx.system_dark();
    let status_key = format!("widget/action-status/{key}");
    let action_status_hash = s.ui.highlighted(&status_key).map(str_hash);
    let version = (
        json_value_hash(spec),
        dark,
        action_status_hash,
        str_hash(session_id),
    );

    rune::memo(key, version, || {
        let t = tok(cx);

        let explicit_family: Option<WidgetFamily> = spec
            .get("family")
            .and_then(|v| serde_json::from_value::<WidgetFamily>(v.clone()).ok())
            .or_else(|| {
                spec.get("families")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(|v| serde_json::from_value::<WidgetFamily>(v.clone()).ok())
            });
        let explicit_name = spec
            .get("name")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty());

        // 1. Wrapper `{ snapshot: WidgetSnapshot, family?, name? }` or `WidgetSummary.latest_snapshot`.
        if let Some(snap_val) = spec.get("snapshot").or_else(|| spec.get("latest_snapshot")) {
            if let Ok(snapshot) = serde_json::from_value::<WidgetSnapshot>(snap_val.clone()) {
                let family = explicit_family.unwrap_or(WidgetFamily::Medium);
                return view_widget_frame(s, cx, key, &snapshot, family, explicit_name);
            }
        }

        // 2. Direct `WidgetSnapshot`.
        if let Ok(snapshot) = serde_json::from_value::<WidgetSnapshot>(spec.clone()) {
            let family = explicit_family.unwrap_or(WidgetFamily::Medium);
            return view_widget_frame(s, cx, key, &snapshot, family, explicit_name);
        }

        // 3. `WidgetSpec` (materialize static data if present).
        if let Ok(wspec) = serde_json::from_value::<WidgetSpec>(spec.clone()) {
            let data = match &wspec.data {
                Some(WidgetDataSource::Static { r#static }) => r#static.clone(),
                _ => Value::Object(serde_json::Map::new()),
            };
            let snapshot = WidgetSnapshot {
                widget_id: wspec.id.clone(),
                rev: wspec.rev,
                generated_ms: wspec.updated_ms,
                stale_after_ms: wspec
                    .updated_ms
                    .saturating_add(wspec.refresh.min_interval_secs * 1000),
                layout: wspec.layout,
                data,
            };
            let family = wspec
                .families
                .first()
                .copied()
                .or(explicit_family)
                .unwrap_or(WidgetFamily::Medium);
            return view_widget_frame(s, cx, key, &snapshot, family, Some(wspec.name.as_str()));
        }

        // 4. Raw `{ layout: WidgetsNode, data?: Value }` or bare `WidgetsNode`.
        let maybe_node = spec
            .get("layout")
            .and_then(|v| serde_json::from_value::<WidgetsNode>(v.clone()).ok())
            .or_else(|| serde_json::from_value::<WidgetsNode>(spec.clone()).ok());
        if let Some(layout) = maybe_node {
            let data = spec
                .get("data")
                .cloned()
                .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
            let snapshot = WidgetSnapshot {
                widget_id: key.to_owned(),
                rev: 1,
                generated_ms: 0,
                stale_after_ms: u64::MAX,
                layout,
                data,
            };
            let family = explicit_family.unwrap_or(WidgetFamily::Medium);
            return view_widget_frame(s, cx, key, &snapshot, family, explicit_name);
        }

        // Fallback card when widget JSON is unrecognized.
        row()
            .w_fit()
            .items_center()
            .gap(8.0)
            .px(12.0)
            .py(8.0)
            .radius(10.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(icons::triangle_alert(14.0, t.status_warning_fg))
            .child(
                text("Widget unavailable")
                    .font(sans(12.0, 16.0, 500.0))
                    .color(t.fg_secondary),
            )
    })
}

/// Render a full [`WidgetSnapshot`] inside its sized iOS/iPadOS WidgetKit card frame
/// (ports `WidgetRenderer.tsx#WidgetFrame`).
pub fn view_widget_frame(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    snapshot: &WidgetSnapshot,
    family: WidgetFamily,
    name: Option<&str>,
) -> El {
    let t = tok(cx);
    let (w, h, radius) = widget_family_size(family);
    let is_accessory = matches!(
        family,
        WidgetFamily::AccessoryCircular
            | WidgetFamily::AccessoryRectangular
            | WidgetFamily::AccessoryInline
    );
    let pad = match family {
        WidgetFamily::AccessoryInline => 4.0,
        WidgetFamily::AccessoryCircular | WidgetFamily::AccessoryRectangular => 8.0,
        _ => 14.0,
    };

    let bg = if is_accessory {
        t.bg_layer_2.alpha(0.7)
    } else {
        t.bg_elevated
    };

    let body = render_widget_node(
        s,
        cx,
        &snapshot.layout,
        &snapshot.data,
        &format!("{key}/root"),
        0,
    );

    let frame = col()
        .key(format!("{key}/frame"))
        .w(w)
        .h(h)
        .min_w(0.0)
        .padding(pad)
        .radius(radius)
        .clip_rounded(radius)
        .fill(bg)
        .border(1.0, t.border_default)
        .child(body.min_w(0.0));

    let status_key = format!("widget/action-status/{key}");
    let action_status = s.ui.highlighted(&status_key);

    let mut outer = col().key(key).w_fit().min_w(0.0).gap(5.0).child(frame);
    if name.is_some() || action_status.is_some() {
        let mut caption = row().items_center().gap(8.0).px(4.0);
        if let Some(n) = name {
            caption = caption.child(
                text(format!("{n} · {}", widget_family_label(family)))
                    .font(sans(11.0, 14.0, 400.0))
                    .color(t.fg_tertiary),
            );
        }
        if let Some(st) = action_status {
            let is_err = st.starts_with("err|");
            let msg = st
                .strip_prefix("ok|")
                .or_else(|| st.strip_prefix("err|"))
                .unwrap_or(st);
            caption = caption.child(
                text(msg)
                    .font(sans(11.0, 14.0, 500.0))
                    .color(if is_err { t.status_danger_fg } else { t.status_success_fg }),
            );
        }
        outer = outer.child(caption);
    }

    outer
}

/// Respond to an incoming `widgets.render-requested@1` wire event by issuing `AnswerWidgetRender`
/// RPC replies (`Started` -> `Done` / `Failed`) (ports `widget-render-client.tsx`).
pub fn handle_widget_render_requested(s: &mut State, req: &WidgetRenderRequested) {
    let (w, h, _) = widget_family_size(req.family);
    let id_start = req.id.clone();
    let session_start = Some(req.session.clone());
    s.rpc.call::<AnswerWidgetRender>(
        (
            id_start,
            WidgetRenderAnswer::Started {
                client: Client::Desktop,
            },
            session_start,
        ),
        |_s, _res, _tx| {},
    );

    let id_done = req.id.clone();
    let session_done = Some(req.session.clone());
    s.rpc.call::<AnswerWidgetRender>(
        (
            id_done,
            WidgetRenderAnswer::Done {
                client: Client::Desktop,
                width: w.round().max(1.0) as u32,
                height: h.round().max(1.0) as u32,
                png_base64: None,
                errors: None,
            },
            session_done,
        ),
        |_s, _res, _tx| {},
    );
}

// ---------------------------------------------------------------------------
// Closed-set 11-node WidgetRenderer implementation
// ---------------------------------------------------------------------------

#[inline]
fn sans(size: f32, lh: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh).family(font::SANS)
}

#[inline]
fn mono(size: f32, lh: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh).mono()
}

fn widget_tone_color(t: &Tok, tone: Option<Tone>) -> Color {
    match tone.unwrap_or(Tone::Default) {
        Tone::Default => t.fg_primary,
        Tone::Muted => t.fg_secondary,
        Tone::Accent => t.fg_accent,
        Tone::Success => t.status_success_fg,
        Tone::Warning => t.status_warning_fg,
        Tone::Danger => t.status_danger_fg,
    }
}

fn render_widget_node(
    s: &State,
    cx: &mut Cx<State>,
    node: &WidgetsNode,
    data: &Value,
    key: &str,
    depth: usize,
) -> El {
    let t = tok(cx);
    if depth > MAX_WIDGET_DEPTH {
        return el().key(key);
    }

    match node {
        WidgetsNode::Stack {
            dir,
            align,
            gap,
            children,
        } => {
            let g = gap.unwrap_or(6.0).clamp(0.0, 32.0) as f32;
            let mut box_el = match dir {
                StackDir::V => col().key(key).w_full().min_w(0.0).gap(g),
                StackDir::H => row().key(key).w_full().min_w(0.0).gap(g),
            };
            box_el = match align.unwrap_or(StackAlign::Leading) {
                StackAlign::Leading => box_el.items_start(),
                StackAlign::Center => box_el.items_center(),
                StackAlign::Trailing => box_el.items_end(),
            };
            for (i, ch) in children.iter().enumerate() {
                box_el = box_el.child(
                    render_widget_node(s, cx, ch, data, &format!("{key}/c{i}"), depth + 1)
                        .min_w(0.0),
                );
            }
            box_el
        }
        WidgetsNode::Text {
            text: tpl,
            style,
            tone,
            lines,
        } => {
            let resolved = resolve_template(tpl, data);
            let font_style = match style {
                WidgetTextStyle::Title => sans(17.0, 21.0, 600.0),
                WidgetTextStyle::Headline => sans(13.5, 18.0, 600.0),
                WidgetTextStyle::Body => sans(12.5, 17.0, 400.0),
                WidgetTextStyle::Caption => sans(11.0, 14.0, 400.0),
                WidgetTextStyle::Mono => mono(11.5, 16.0, 400.0).features("'tnum' 1"),
            };
            let mut txt = text(resolved)
                .key(key)
                .font(font_style)
                .color(widget_tone_color(t, *tone))
                .wrap();
            if let Some(max_l) = lines {
                txt = txt.max_lines((*max_l).max(1) as usize);
            }
            txt
        }
        WidgetsNode::Metric {
            label,
            value,
            delta,
            trend,
        } => {
            let lbl = resolve_template(label, data);
            let val = resolve_template(value, data);
            let mut out = col()
                .key(key)
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(lbl)
                        .font(sans(10.5, 14.0, 500.0))
                        .color(t.fg_secondary)
                        .max_lines(1),
                )
                .child(
                    text(val)
                        .font(sans(22.0, 25.0, 600.0).features("'tnum' 1"))
                        .color(t.fg_primary)
                        .max_lines(1),
                );

            if let Some(d_tpl) = delta {
                let d_txt = resolve_template(d_tpl, data);
                if !d_txt.is_empty() {
                    let trend_color = match trend.unwrap_or(Trend::Flat) {
                        Trend::Up => t.status_success_fg,
                        Trend::Down => t.status_danger_fg,
                        Trend::Flat => t.fg_tertiary,
                    };
                    let icon = match trend.unwrap_or(Trend::Flat) {
                        Trend::Up => icons::trending_up(11.0, trend_color),
                        Trend::Down => icons::trending_down(11.0, trend_color),
                        Trend::Flat => icons::minus(10.0, trend_color),
                    };
                    out = out.child(
                        row()
                            .items_center()
                            .gap(3.0)
                            .child(icon)
                            .child(
                                text(d_txt)
                                    .font(sans(11.0, 14.0, 500.0).features("'tnum' 1"))
                                    .color(trend_color),
                            ),
                    );
                }
            }
            out
        }
        WidgetsNode::Gauge {
            value,
            min,
            max,
            label,
        } => {
            let lo = min.unwrap_or(0.0);
            let hi = max.unwrap_or(100.0);
            let v = resolve_number_or_bind(value, data);
            let frac = ((v - lo) / (hi - lo).abs().max(1e-9)).clamp(0.0, 1.0) as f32;

            let w = 64.0_f32;
            let h = 40.0_f32;
            let track = Path::arc([w * 0.5, h - 6.0], 24.0, PI, 2.0 * PI);
            let mut shape = Shape::new()
                .view_box(w, h)
                .stroke_path(&track, 6.0, LineCap::Round, t.bg_layer_2);
            if frac > 0.005 {
                let active = Path::arc([w * 0.5, h - 6.0], 24.0, PI, PI + PI * frac);
                shape = shape.stroke_path(&active, 6.0, LineCap::Round, t.fg_accent);
            }

            let mut out = col()
                .key(key)
                .items_center()
                .gap(2.0)
                .child(canvas(shape).size(w, h).a11y_hidden())
                .child(
                    text(format!("{v:.0}"))
                        .font(sans(12.0, 15.0, 600.0).features("'tnum' 1"))
                        .color(t.fg_primary),
                );
            if let Some(lbl) = label {
                let resolved = resolve_template(lbl, data);
                if !resolved.is_empty() {
                    out = out.child(
                        text(resolved)
                            .font(sans(10.0, 13.0, 400.0))
                            .color(t.fg_secondary)
                            .max_lines(1),
                    );
                }
            }
            out
        }
        WidgetsNode::Sparkline { values } => {
            let nums = resolve_values_or_bind(values, data);
            if nums.len() < 2 {
                return el().key(key).h(26.0);
            }
            let w = 136.0_f32;
            let h = 28.0_f32;
            let min_v = nums.iter().copied().fold(f64::INFINITY, f64::min);
            let max_v = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let span = (max_v - min_v).max(1e-9);
            let pad = 2.5_f32;
            let step = (w - pad * 2.0) / (nums.len() - 1) as f32;
            let pts: Vec<[f32; 2]> = nums
                .iter()
                .enumerate()
                .map(|(i, &v)| {
                    let x = pad + i as f32 * step;
                    let norm = ((v - min_v) / span) as f32;
                    let y = (h - pad) - norm * (h - pad * 2.0);
                    [x, y]
                })
                .collect();
            let shape = Shape::new().view_box(w, h).stroke(pts, 1.75, t.fg_accent);
            canvas(shape).key(key).size(w, h).a11y_hidden()
        }
        WidgetsNode::List { items, max } => {
            let resolved = resolve_items_or_bind(items, data);
            let cap = max.unwrap_or(5) as usize;
            let mut list = col().key(key).w_full().min_w(0.0).gap(4.0);
            for (idx, item) in resolved.iter().take(cap).enumerate() {
                let title = resolve_template(&item.title, data);
                let detail = item
                    .detail
                    .as_deref()
                    .map(|d| resolve_template(d, data))
                    .filter(|v| !v.is_empty());
                let fg = widget_tone_color(t, item.tone);

                let mut r = row()
                    .key(format!("{key}/li/{idx}"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .gap(6.0)
                    .child(
                        text(title)
                            .font(sans(11.5, 15.0, 500.0))
                            .color(fg)
                            .grow(1.0)
                            .min_w(0.0)
                            .max_lines(1),
                    );
                if let Some(det) = detail {
                    r = r.child(
                        text(det)
                            .font(sans(11.0, 14.0, 400.0).features("'tnum' 1"))
                            .color(t.fg_tertiary)
                            .max_lines(1),
                    );
                }
                list = list.child(r);
            }
            list
        }
        WidgetsNode::Symbol { name, tone } => {
            let color = widget_tone_color(t, *tone);
            el().key(key).child(render_sf_symbol(name, 14.0, color))
        }
        WidgetsNode::Spacer => spacer().key(key),
        WidgetsNode::Divider => row()
            .key(key)
            .w_full()
            .py(2.0)
            .child(hairline(t.border_subtle).w_full()),
        WidgetsNode::Button {
            label,
            symbol,
            intent,
        } => {
            let lbl = resolve_template(label, data);
            let mut btn = row()
                .key(key)
                .w_fit()
                .items_center()
                .gap(5.0)
                .px(9.0)
                .py(5.0)
                .radius(8.0)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_default)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_3)
                .press_on_return()
                .label(lbl.clone());

            if let Some(sym) = symbol.as_deref().filter(|s| !s.is_empty()) {
                btn = btn.child(render_sf_symbol(sym, 12.0, t.fg_accent));
            }
            btn = btn.child(
                text(lbl)
                    .font(sans(11.5, 15.0, 500.0))
                    .color(t.fg_primary),
            );

            match intent.clone() {
                ButtonIntent::OpenUrl { url } => {
                    let resolved_url = resolve_template(&url, data);
                    btn = btn.on_press(move |_s: &mut State, tx: &mut Tx| {
                        let _ = tx.open_url(&resolved_url);
                    });
                }
                ButtonIntent::DeckAction { deck, action, args } => {
                    let resolved_deck = resolve_template(&deck, data);
                    let resolved_action = resolve_template(&action, data);
                    let payload = args.unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                    let req_id = format!("widget_{key}_{resolved_action}");
                    let status_key = format!(
                        "widget/action-status/{}",
                        key.split("/root").next().unwrap_or(key)
                    );
                    btn = btn.on_press(move |s: &mut State| {
                        let sk = status_key.clone();
                        let act = resolved_action.clone();
                        s.rpc.call::<DeckInteract>(
                            (
                                resolved_deck.clone(),
                                resolved_action.clone(),
                                payload.clone(),
                                req_id.clone(),
                                None,
                                None,
                            ),
                            move |s, res, _tx| match res {
                                Ok(resp) if resp.ok => {
                                    s.ui.set_highlighted(sk, format!("ok|{act} sent"));
                                }
                                Ok(resp) => {
                                    let msg = resp.error.unwrap_or_else(|| format!("{act} failed"));
                                    s.ui.set_highlighted(sk, format!("err|{msg}"));
                                }
                                Err(err) => {
                                    s.ui.set_highlighted(sk, format!("err|{err}"));
                                }
                            },
                        );
                    });
                }
            }
            btn
        }
        WidgetsNode::Date { date, style } => {
            let resolved = resolve_template(date, data);
            let formatted = format_widget_date(&resolved, *style);
            text(formatted)
                .key(key)
                .font(sans(11.0, 14.0, 500.0).features("'tnum' 1"))
                .color(t.fg_secondary)
        }
    }
}

/// Map Apple SF Symbol names used by WidgetKit specs onto theuth's `crate::icons` Lucide vectors
/// (ports `SF_SYMBOL_MAP` in `WidgetRenderer.tsx`).
fn render_sf_symbol(name: &str, size: f32, color: Color) -> El {
    match name {
        "checkmark.circle.fill" | "checkmark.circle" | "checkmark" => {
            icons::check_circle_2(size, color)
        }
        "exclamationmark.triangle.fill" | "exclamationmark.triangle" => {
            icons::triangle_alert(size, color)
        }
        "xmark.circle.fill" | "xmark.circle" => icons::circle_x(size, color),
        "bolt.fill" | "bolt" => icons::bolt(size, color),
        "flame.fill" | "flame" => icons::flame(size, color),
        "clock" | "clock.fill" => icons::clock(size, color),
        "calendar" => icons::calendar(size, color),
        "cpu" | "cpu.fill" => icons::cpu(size, color),
        "server.rack" => icons::server(size, color),
        "globe" => icons::globe(size, color),
        "envelope" | "envelope.fill" => icons::mail(size, color),
        "bell" | "bell.fill" => icons::bell(size, color),
        "star" | "star.fill" => icons::star(size, color),
        "heart" | "heart.fill" => icons::heart(size, color),
        "flag" | "flag.fill" => icons::flag(size, color),
        "tray" | "tray.fill" => icons::inbox(size, color),
        "bubble.left" | "bubble.left.fill" => icons::message_square(size, color),
        "network" => icons::network(size, color),
        "terminal" | "terminal.fill" => icons::terminal(size, color),
        "hammer" | "hammer.fill" => icons::hammer(size, color),
        "cloud" | "cloud.fill" => icons::cloud(size, color),
        "video" | "video.fill" => icons::video(size, color),
        "link" => icons::link_2(size, color),
        "person" | "person.fill" => icons::user(size, color),
        "chart.line.uptrend.xyaxis" => icons::trending_up(size, color),
        "waveform.path.ecg" => icons::activity(size, color),
        "arrow.up" => icons::arrow_up(size, color),
        "arrow.down" => icons::arrow_down(size, color),
        "arrow.right" => icons::arrow_right(size, color),
        "arrow.up.right" => icons::arrow_up_right(size, color),
        "arrow.down.right" => icons::arrow_down_right(size, color),
        "sparkles" => icons::sparkles(size, color),
        "square.stack.3d.up" => icons::layers(size, color),
        "info.circle" | "info.circle.fill" => icons::info(size, color),
        _ => icons::circle_help(size, color),
    }
}

/// Format an ISO-8601 date string or Unix millisecond timestamp for `WidgetsNode::Date`.
pub fn format_widget_date(raw: &str, style: DateStyle) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "—".to_owned();
    }
    match style {
        DateStyle::Time => {
            if let Some((_, time_part)) = trimmed.split_once('T') {
                let hhmm: String = time_part.chars().take(5).collect();
                if !hhmm.is_empty() {
                    return hhmm;
                }
            }
            trimmed.to_owned()
        }
        DateStyle::Date => {
            if let Some((date_part, _)) = trimmed.split_once('T') {
                return date_part.to_owned();
            }
            trimmed.to_owned()
        }
        DateStyle::Relative => {
            // If numeric epoch ms, render concise human offset against current system time.
            if let Ok(ms) = trimmed.parse::<u64>() {
                if let Ok(dur) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
                    let now_ms = dur.as_millis() as u64;
                    let diff_secs = now_ms.abs_diff(ms) / 1000;
                    let suffix = if ms <= now_ms { "ago" } else { "from now" };
                    if diff_secs < 60 {
                        return format!("{diff_secs}s {suffix}");
                    } else if diff_secs < 3600 {
                        return format!("{}m {suffix}", diff_secs / 60);
                    } else if diff_secs < 86_400 {
                        return format!("{}h {suffix}", diff_secs / 3600);
                    } else {
                        return format!("{}d {suffix}", diff_secs / 86_400);
                    }
                }
            }
            trimmed.to_owned()
        }
    }
}
