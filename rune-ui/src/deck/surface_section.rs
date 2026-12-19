//! `json-render` and `model3d` Deck section renderers (`SectionKind::JsonRender` & `SectionKind::Model3d`).
//!
//! Ported from `crates/desktop/ui/src/components/decks/DeckSurfaceSection.tsx`.
//!
//! Capabilities:
//! - Full-spec replacement when live data under `data_key` is itself a `{ root, elements }` spec.
//! - Element-level `props.bind` live data resolution (objects merge into props, arrays populate
//!   `rows`/`points`/`items`/`metrics`/`values` according to component type, scalars populate
//!   `value`/`text`/`content`) with automatic `Table`/`Metric`/`MetricGrid`/`BarChart`/
//!   `LineChart`/`Sparkline` normalization and `"bind"` key stripping before rendering.
//! - AST-safe `{{path|default}}` template interpolation across JSON strings (including
//!   `ActionButton.args_json` nested JSON templates) so untrusted strings can never break JSON
//!   syntax.
//! - Interactive `DeckInteractCtx` passed straight into `crate::session::surface::registry` so
//!   `ActionButton`, `RuntimeControls`, and `ResultBanner` route through `DeckInteract`.
//! - Inline readable parse/validation error card with `Show spec` / `Hide spec` disclosure.
//! - `view_model3d` for `SectionKind::Model3d` sections with `{{path|default}}` JSON template
//!   interpolation and `crate::session::model3d_card::view_fence`.

use rune::{Align, Cursor, Cx, El, col, el, row, text};
use serde_json::{Map, Value};

use crate::app::State;
use crate::icons;
use crate::session::model3d_card;
use crate::session::surface::{self, DeckInteractCtx, FenceCtx};
use crate::theme::{text_xs, text_xs_mono, tok, weight};
use crate::wire::types::{DeckSection, DecksRuntimeState};

/// Traverse a dot-separated path (supporting array indices) inside a JSON object/array.
pub fn lookup_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Some(root);
    }
    let mut cur = root;
    for seg in trimmed.split('.') {
        if seg.is_empty() {
            continue;
        }
        cur = match cur {
            Value::Object(map) => map.get(seg)?,
            Value::Array(arr) => arr.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn format_scalar(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Interpolate `{{path|default}}` tokens inside a single string against `data`.
fn interpolate_string(s: &str, data: Option<&Value>) -> String {
    if !s.contains("{{") {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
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
        let resolved = data.and_then(|d| lookup_path(d, path));
        match resolved {
            Some(v) if !v.is_null() => out.push_str(&format_scalar(v)),
            _ => {
                if let Some(fb) = fallback {
                    out.push_str(fb);
                } else {
                    out.push_str("—");
                }
            }
        }
        rest = &after_open[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Recursively interpolate `{{path|default}}` inside a parsed JSON AST (never breaking JSON
/// structure even if live data contains quotes, backslashes, or newlines).
fn interpolate_json_ast(val: Value, data: Option<&Value>) -> Value {
    match val {
        Value::String(s) => {
            // Exact single-token match `"{{path}}"` preserves typed JSON numbers/booleans/arrays
            // when no fallback pipe is used and the value is resolved.
            let trimmed = s.trim();
            if trimmed.starts_with("{{")
                && trimmed.ends_with("}}")
                && trimmed[2..trimmed.len() - 2].find("{{").is_none()
                && !trimmed.contains('|')
            {
                let path = trimmed[2..trimmed.len() - 2].trim();
                if let Some(found) = data.and_then(|d| lookup_path(d, path))
                    && !found.is_null()
                {
                    return found.clone();
                }
            }
            Value::String(interpolate_string(&s, data))
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| interpolate_json_ast(item, data))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if k == "args_json"
                    && let Value::String(raw_args) = &v
                    && let Ok(parsed_args) = serde_json::from_str::<Value>(raw_args)
                {
                    let interp = interpolate_json_ast(parsed_args, data);
                    out.insert(
                        k,
                        Value::String(serde_json::to_string(&interp).unwrap_or_else(|_| raw_args.clone())),
                    );
                    continue;
                }
                out.insert(k, interpolate_json_ast(v, data));
            }
            Value::Object(out)
        }
        other => other,
    }
}

/// Parse a Deck JSON template and interpolate `{{path|default}}` safely across its AST.
pub fn interpolate_deck_json_template(raw: &str, data: Option<&Value>) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Section content is empty.".to_owned());
    }
    let parsed: Value = serde_json::from_str(trimmed).map_err(|e| format!("Invalid JSON: {e}"))?;
    Ok(interpolate_json_ast(parsed, data))
}

fn is_full_spec_object(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.get("root").and_then(Value::as_str).is_some() && o.get("elements").and_then(Value::as_object).is_some())
}

/// Apply section-level `data_key` replacement and element-level `props.bind` live data bindings
/// to a parsed `json-render` spec.
///
/// Mirrors `applyDeckBindings` in `DeckSurfaceSection.tsx`:
/// - If `data_key` resolves to a complete `{ root, elements }` spec, replaces the spec directly.
/// - Otherwise resolves each element's `props.bind` against the bound frame (or root frame),
///   merging objects, mapping arrays onto component-appropriate props (`rows`/`points`/`metrics`/
///   `values`/`items`), mapping scalars onto `value`/`text`, normalizing `Table` row objects into
///   ordered cell arrays, and stripping `"bind"` keys so downstream validation stays clean.
pub fn apply_deck_bindings(
    mut spec: Value,
    live_root: Option<&Value>,
    data_key: Option<&str>,
) -> Value {
    let section_frame = live_root.and_then(|root| {
        if let Some(dk) = data_key.map(str::trim).filter(|k| !k.is_empty()) {
            lookup_path(root, dk)
        } else {
            Some(root)
        }
    });

    if let Some(bound) = section_frame
        && is_full_spec_object(bound)
    {
        return bound.clone();
    }

    let Some(elements) = spec.get_mut("elements").and_then(Value::as_object_mut) else {
        return spec;
    };

    for (_id, el_val) in elements.iter_mut() {
        let Some(el_obj) = el_val.as_object_mut() else {
            continue;
        };
        let kind = el_obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let Some(props) = el_obj.get_mut("props").and_then(Value::as_object_mut) else {
            continue;
        };
        let bind_path = props
            .remove("bind")
            .and_then(|v| v.as_str().map(str::to_owned));

        let Some(path) = bind_path.filter(|p| !p.trim().is_empty()) else {
            continue;
        };

        let resolved = section_frame
            .and_then(|sf| lookup_path(sf, &path))
            .or_else(|| live_root.and_then(|lr| lookup_path(lr, &path)));

        let Some(bound_val) = resolved else {
            continue;
        };

        apply_bound_value_to_props(&kind, props, bound_val);
    }

    spec
}

fn apply_bound_value_to_props(kind: &str, props: &mut Map<String, Value>, val: &Value) {
    match val {
        Value::Object(obj) => {
            for (k, v) in obj {
                props.insert(k.clone(), v.clone());
            }
            if kind == "Table" {
                normalize_table_props(props);
            }
        }
        Value::Array(arr) => match kind {
            "Table" => {
                props.insert("rows".to_owned(), Value::Array(arr.clone()));
                normalize_table_props(props);
            }
            "MetricGrid" => {
                props.insert("metrics".to_owned(), Value::Array(arr.clone()));
            }
            "BarChart" | "LineChart" => {
                props.insert("points".to_owned(), Value::Array(arr.clone()));
            }
            "Sparkline" => {
                let nums: Vec<Value> = arr
                    .iter()
                    .filter_map(|v| {
                        v.as_f64()
                            .or_else(|| v.get("value").and_then(Value::as_f64))
                            .or_else(|| v.get("y").and_then(Value::as_f64))
                            .and_then(serde_json::Number::from_f64)
                            .map(Value::Number)
                    })
                    .collect();
                props.insert("values".to_owned(), Value::Array(nums));
            }
            _ => {
                props.insert("items".to_owned(), Value::Array(arr.clone()));
            }
        },
        scalar => match kind {
            "Metric" => {
                props.insert("value".to_owned(), Value::String(format_scalar(scalar)));
            }
            "Badge" | "Text" | "Heading" | "Callout" => {
                props.insert("text".to_owned(), Value::String(format_scalar(scalar)));
            }
            "Progress" => {
                if let Some(n) = scalar.as_f64().and_then(serde_json::Number::from_f64) {
                    props.insert("value".to_owned(), Value::Number(n));
                }
            }
            _ => {
                props.insert("value".to_owned(), scalar.clone());
            }
        },
    }
}

/// Normalize `Table` rows: if `rows` contains objects instead of arrays, infer or align against
/// `columns` so `surface::registry`'s Table renderer displays every column cleanly.
fn normalize_table_props(props: &mut Map<String, Value>) {
    let Some(rows_arr) = props.get("rows").and_then(Value::as_array) else {
        return;
    };
    let has_object_rows = rows_arr.iter().any(Value::is_object);
    if !has_object_rows {
        return;
    }

    let mut inferred_columns: Option<Vec<Value>> = None;
    let col_keys: Vec<String> = if let Some(cols) = props.get("columns").and_then(Value::as_array) {
        cols.iter()
            .filter_map(|c| {
                c.as_str()
                    .map(str::to_owned)
                    .or_else(|| c.get("key").and_then(Value::as_str).map(str::to_owned))
                    .or_else(|| c.get("label").and_then(Value::as_str).map(str::to_owned))
            })
            .collect()
    } else if let Some(first_obj) = rows_arr.iter().find_map(Value::as_object) {
        let keys: Vec<String> = first_obj.keys().cloned().collect();
        inferred_columns = Some(keys.iter().map(|k| Value::String(k.clone())).collect());
        keys
    } else {
        return;
    };

    if col_keys.is_empty() {
        return;
    }

    let normalized_rows: Vec<Value> = rows_arr
        .iter()
        .map(|row_val| match row_val {
            Value::Object(obj) => {
                let cells: Vec<Value> = col_keys
                    .iter()
                    .map(|k| {
                        obj.get(k)
                            .map(|v| Value::String(format_scalar(v)))
                            .unwrap_or_else(|| Value::String(String::new()))
                    })
                    .collect();
                Value::Array(cells)
            }
            other => other.clone(),
        })
        .collect();
    if let Some(cols) = inferred_columns {
        props.insert("columns".to_owned(), Value::Array(cols));
    }
    props.insert("rows".to_owned(), Value::Array(normalized_rows));
}

fn runtime_state_label(st: DecksRuntimeState) -> &'static str {
    match st {
        DecksRuntimeState::Stopped => "stopped",
        DecksRuntimeState::Starting => "starting",
        DecksRuntimeState::Streaming => "streaming",
        DecksRuntimeState::Paused => "paused",
        DecksRuntimeState::ScheduledIdle => "scheduled_idle",
        DecksRuntimeState::WaitingApproval => "waiting_approval",
        DecksRuntimeState::Error => "error",
    }
}

/// Build the `DeckInteractCtx` attached to `json-render` surface actions inside a Deck section.
pub fn build_deck_interact_ctx(s: &State, deck_id: &str) -> DeckInteractCtx {
    let entry = s.deck.open.get(deck_id);
    let detail = entry.and_then(|e| e.detail.as_ref());
    DeckInteractCtx {
        deck_id: deck_id.to_owned(),
        runtime_state: detail.map(|d| runtime_state_label(d.runtime.state).to_owned()),
        stale: detail.is_some_and(|d| d.runtime.stale),
        run_epoch: detail.map(|d| d.runtime.run_epoch),
        script_rev: detail.and_then(|d| d.active_script.as_ref()).map(|sc| sc.rev),
    }
}

fn resolve_live_data<'a>(s: &'a State, deck_id: &str) -> Option<&'a Value> {
    let entry = s.deck.open.get(deck_id)?;
    entry
        .live_data
        .as_ref()
        .or_else(|| entry.detail.as_ref().and_then(|d| d.live_frame.as_ref()).map(|f| &f.data))
        .or_else(|| entry.detail.as_ref().and_then(|d| d.last_snapshot.as_ref()).map(|sn| &sn.data))
}

/// Frozen seam (`CONTRACT.md`): render a `SectionKind::JsonRender` section via
/// `crate::session::surface::registry` with live data bindings and `DeckInteract` routing.
pub fn view(s: &State, cx: &mut Cx<State>, deck_id: &str, section: &DeckSection) -> El {
    let live_root = resolve_live_data(s, deck_id);
    let section_frame = live_root.and_then(|root| {
        if let Some(dk) = section.data_key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            lookup_path(root, dk)
        } else {
            Some(root)
        }
    });

    let interpolated = match interpolate_deck_json_template(&section.content, section_frame.or(live_root)) {
        Ok(val) => val,
        Err(err) => {
            return render_spec_error_card(
                s,
                cx,
                &format!("deck/surface-err/{deck_id}/{}", section.id),
                "Could not parse json-render section",
                &err,
                &section.content,
            );
        }
    };

    let bound_val = apply_deck_bindings(interpolated, live_root, section.data_key.as_deref());
    let serialized = match serde_json::to_string(&bound_val) {
        Ok(s) => s,
        Err(err) => {
            return render_spec_error_card(
                s,
                cx,
                &format!("deck/surface-ser-err/{deck_id}/{}", section.id),
                "Could not serialize bound json-render spec",
                &err.to_string(),
                &section.content,
            );
        }
    };

    let deck_ctx = build_deck_interact_ctx(s, deck_id);
    let session_id = s
        .deck
        .open
        .get(deck_id)
        .and_then(|e| e.detail.as_ref())
        .map(|d| d.runtime.session_id.clone())
        .unwrap_or_default();

    let fence_ctx = FenceCtx {
        streaming: false,
        session_id,
        bare: true,
        deck: Some(deck_ctx),
    };

    match surface::parse::parse_spec_detailed(&serialized, false) {
        Ok(_) => surface::view_json_render_fence_with_ctx(
            s,
            cx,
            &format!("deck/surface/{deck_id}/{}", section.id),
            &serialized,
            &fence_ctx,
        ),
        Err(err) => render_spec_error_card(
            s,
            cx,
            &format!("deck/surface-invalid/{deck_id}/{}", section.id),
            "Invalid json-render specification",
            &err,
            &section.content,
        ),
    }
}

/// Render a `SectionKind::Model3d` section (`DeckModel3dSection` in `DeckSurfaceSection.tsx`).
///
/// Interpolates `{{path|default}}` templates against the bound live frame and renders the 3D
/// model or `.scene3d` visualization via `crate::session::model3d_card::view_fence`, falling
/// back to an inline readable error card with `Show spec`/`Hide spec` toggle on invalid JSON.
pub fn view_model3d(s: &State, cx: &mut Cx<State>, deck_id: &str, section: &DeckSection) -> El {
    let live_root = resolve_live_data(s, deck_id);
    let section_frame = live_root.and_then(|root| {
        if let Some(dk) = section.data_key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            lookup_path(root, dk)
        } else {
            Some(root)
        }
    });

    let interpolated = match interpolate_deck_json_template(&section.content, section_frame.or(live_root)) {
        Ok(val) => val,
        Err(err) => {
            return render_spec_error_card(
                s,
                cx,
                &format!("deck/model3d-err/{deck_id}/{}", section.id),
                "Could not parse 3D section spec",
                &err,
                &section.content,
            );
        }
    };

    let serialized = serde_json::to_string(&interpolated).unwrap_or_else(|_| section.content.clone());

    // Validate `.scene3d` payloads when not referencing a model artifact/code/path so syntax
    // errors show a helpful inline card matching `DeckModel3dSection`.
    if let Some(obj) = interpolated.as_object() {
        let is_model_ref = obj.contains_key("artifact")
            || ((obj.contains_key("code") || obj.contains_key("path"))
                && !obj.contains_key("layers")
                && !obj.contains_key("spec"));
        if !is_model_ref
            && let Err(err) = model3d_card::parse_scene3d_json(&serialized)
        {
            return render_spec_error_card(
                s,
                cx,
                &format!("deck/model3d-scene-err/{deck_id}/{}", section.id),
                "Invalid 3D scene specification",
                &err,
                &section.content,
            );
        }
    }

    let session_id = s
        .deck
        .open
        .get(deck_id)
        .and_then(|e| e.detail.as_ref())
        .map(|d| d.runtime.session_id.clone())
        .unwrap_or_default();

    let height = section.height.map(|h| (h as f32).clamp(180.0, 960.0));
    model3d_card::view_fence(
        s,
        cx,
        &format!("deck/model3d/{deck_id}/{}", section.id),
        &serialized,
        false,
        true,
        height,
        &session_id,
    )
}

/// Inline readable error card with collapsible `Show spec` / `Hide spec` raw JSON disclosure.
fn render_spec_error_card(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    heading: &str,
    message: &str,
    raw_source: &str,
) -> El {
    let t = tok(cx);
    let src_toggle_key = format!("{key}/show-spec");
    let show_spec = s.ui.is_open(&src_toggle_key);
    let tk = src_toggle_key.clone();

    let toggle_btn = row()
        .key(format!("{key}/toggle"))
        .items_center()
        .gap(4.0)
        .px(6.0).py(2.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .hover_fill(t.destructive.alpha(0.12))
        .press_on_return()
        .on_press(move |st: &mut State| {
            st.ui.toggle(&tk);
        })
        .child(icons::render(&icons::raw::CODE, 11.0, t.destructive))
        .child(
            text(if show_spec { "Hide spec" } else { "Show spec" })
                .font(text_xs(weight::MEDIUM))
                .color(t.destructive),
        );

    let mut box_el = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .padding(10.0)
        .radius(6.0)
        .fill(t.destructive.alpha(0.06))
        .border(1.0, t.destructive.alpha(0.28))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .child(icons::render(&icons::raw::TRIANGLE_ALERT, 14.0, t.destructive))
                .child(
                    text(heading)
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.destructive)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(toggle_btn),
        )
        .child(
            text(message)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );

    if show_spec {
        box_el = box_el.child(
            el()
                .key(format!("{key}/raw"))
                .w_full()
                .min_w(0.0)
                .padding(8.0)
                .radius(4.0)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(
                    text(raw_source)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                ),
        );
    }

    box_el
}
