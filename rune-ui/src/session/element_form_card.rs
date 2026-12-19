//! Dynamic browser/element form card (`ElementFormCard`) + `lib/element-form` helpers.
//!
//! Field values are persisted directly in `s.session.forms[form_id].values` so unrelated
//! transcript streaming events never wipe in-progress user entries.
//!
//! Lane: `session-approvals`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/ElementFormCard.tsx`
//! - `crates/desktop/ui/src/lib/element-form.ts`

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use rune::{Cursor, Cx, El, Key, KeyEvent, Tx, col, el, row, text};
use serde_json::Value;

use crate::app::State;
use crate::icons;
use crate::session::{CardCtx, PendingElementForm};
use crate::theme::{radius, sp, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, SelectEntry, SelectOption, SelectProps, SelectSize,
    button_with, select_with,
};
use crate::wire::methods;
use crate::wire::types::{ElementFormAnswer, ElementFormOutcome};

// ---------------------------------------------------------------------------
// `lib/element-form.ts` pure helpers
// ---------------------------------------------------------------------------

/// Return `(is_https, host_or_origin)` for display (`originLabel` in `lib/element-form.ts`).
pub fn origin_label(origin: &str) -> (bool, String) {
    let trimmed = origin.trim();
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let host = rest.split('/').next().unwrap_or(rest);
        (true, host.to_owned())
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        let host = rest.split('/').next().unwrap_or(rest);
        (false, host.to_owned())
    } else {
        (false, trimmed.to_owned())
    }
}

/// Human-readable browser source label (`sourceLabel` in `lib/element-form.ts`).
pub fn source_label(source: Option<&str>) -> String {
    match source.map(str::trim).unwrap_or("") {
        "" => "Browser form".to_owned(),
        "chrome" | "chromium" => "Chrome".to_owned(),
        "safari" => "Safari".to_owned(),
        "firefox" => "Firefox".to_owned(),
        "webkit" | "webview" => "WebView".to_owned(),
        other => other.to_owned(),
    }
}

/// Outcome display text (`outcomeText` in `lib/element-form.ts`).
pub fn outcome_text(outcome: ElementFormOutcome, host: &str) -> String {
    match outcome {
        ElementFormOutcome::Submitted => {
            if host.is_empty() {
                "Submitted".to_owned()
            } else {
                format!("Submitted to {host}")
            }
        }
        ElementFormOutcome::Cancelled => "Cancelled — nothing was typed.".to_owned(),
        ElementFormOutcome::Stale => "Page changed before submitting — nothing was typed.".to_owned(),
        ElementFormOutcome::Timeout => "Timed out waiting for input.".to_owned(),
    }
}

/// Parse outcome from a receipt string (`outcomeOfReceipt`).
pub fn outcome_of_receipt(receipt: &str) -> Option<ElementFormOutcome> {
    let lower = receipt.to_ascii_lowercase();
    if lower.contains("submitted") {
        Some(ElementFormOutcome::Submitted)
    } else if lower.contains("cancelled") || lower.contains("canceled") {
        Some(ElementFormOutcome::Cancelled)
    } else if lower.contains("stale") || lower.contains("changed") {
        Some(ElementFormOutcome::Stale)
    } else if lower.contains("timeout") || lower.contains("timed out") {
        Some(ElementFormOutcome::Timeout)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Dynamic schema field parsing & validation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Password,
    Textarea,
    Number,
    Select,
    Checkbox,
    Radio,
    Date,
}

impl FieldKind {
    pub fn from_type_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "password" | "secret" => Self::Password,
            "textarea" | "multiline" | "longtext" => Self::Textarea,
            "number" | "integer" | "int" | "float" | "range" => Self::Number,
            "select" | "dropdown" | "enum" => Self::Select,
            "checkbox" | "boolean" | "bool" | "toggle" => Self::Checkbox,
            "radio" => Self::Radio,
            "date" | "datetime" | "datetime-local" | "time" => Self::Date,
            _ => Self::Text,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ParsedFormField {
    pub key: String,
    pub label: String,
    pub kind: FieldKind,
    pub required: bool,
    pub placeholder: Option<String>,
    pub options: Vec<(String, String)>,
    pub raw_type: String,
}

/// Parse form fields from `form.schema` (supports both `fields: [...]` array from `ElementFormField`
/// and JSON-Schema `properties: { ... }`).
pub fn parse_form_fields(schema: &Value) -> Vec<ParsedFormField> {
    let mut out = Vec::new();

    if let Some(arr) = schema.get("fields").and_then(Value::as_array) {
        for (idx, item) in arr.iter().enumerate() {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let raw_type = obj
                .get("kind")
                .or_else(|| obj.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("text");
            if raw_type.eq_ignore_ascii_case("submit") || raw_type.eq_ignore_ascii_case("hidden") {
                continue;
            }
            let key = obj
                .get("index")
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .or_else(|| {
                    obj.get("name")
                        .or_else(|| obj.get("id"))
                        .or_else(|| obj.get("key"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| idx.to_string());
            let label = obj
                .get("label")
                .or_else(|| obj.get("title"))
                .or_else(|| obj.get("name"))
                .or_else(|| obj.get("placeholder"))
                .and_then(Value::as_str)
                .unwrap_or(&key)
                .trim()
                .to_owned();
            let required = obj
                .get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let placeholder = obj
                .get("placeholder")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let options = parse_options(obj.get("options").or_else(|| obj.get("enum")));

            out.push(ParsedFormField {
                key,
                label,
                kind: FieldKind::from_type_str(raw_type),
                required,
                placeholder,
                options,
                raw_type: raw_type.to_owned(),
            });
        }
        return out;
    }

    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        let req_set: BTreeSet<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        for (k, prop) in props {
            let Some(obj) = prop.as_object() else {
                continue;
            };
            let raw_type = obj
                .get("format")
                .and_then(Value::as_str)
                .filter(|f| matches!(*f, "date" | "date-time" | "password" | "email"))
                .or_else(|| obj.get("type").and_then(Value::as_str))
                .unwrap_or("text");
            let options = parse_options(obj.get("enum").or_else(|| obj.get("options")));
            let kind = if !options.is_empty() {
                FieldKind::Select
            } else {
                FieldKind::from_type_str(raw_type)
            };
            let label = obj
                .get("title")
                .or_else(|| obj.get("label"))
                .and_then(Value::as_str)
                .unwrap_or(k)
                .to_owned();
            let placeholder = obj
                .get("placeholder")
                .or_else(|| obj.get("description"))
                .and_then(Value::as_str)
                .map(str::to_owned);

            out.push(ParsedFormField {
                key: k.clone(),
                label,
                kind,
                required: req_set.contains(k.as_str()),
                placeholder,
                options,
                raw_type: raw_type.to_owned(),
            });
        }
    }

    out
}

fn parse_options(val: Option<&Value>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(arr) = val.and_then(Value::as_array) else {
        return out;
    };
    for item in arr {
        if let Some(s) = item.as_str() {
            out.push((s.to_owned(), s.to_owned()));
        } else if let Some(obj) = item.as_object() {
            let v = obj
                .get("value")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let lbl = obj
                .get("label")
                .or_else(|| obj.get("text"))
                .and_then(Value::as_str)
                .unwrap_or(&v)
                .to_owned();
            if !v.is_empty() || !lbl.is_empty() {
                out.push((v, lbl));
            }
        }
    }
    out
}

fn field_string_value(form: &PendingElementForm, key: &str) -> String {
    match form.values.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => {
            if *b {
                "true".to_owned()
            } else {
                String::new()
            }
        }
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Validate all fields and return a map of `field_key -> error message`.
pub fn validate_fields(
    fields: &[ParsedFormField],
    form: &PendingElementForm,
) -> BTreeMap<String, String> {
    let mut errors = BTreeMap::new();
    for f in fields {
        let val = field_string_value(form, &f.key);
        let trimmed = val.trim();
        if f.required {
            let empty = match f.kind {
                FieldKind::Checkbox => trimmed != "true",
                _ => trimmed.is_empty(),
            };
            if empty {
                errors.insert(f.key.clone(), format!("{} is required.", f.label));
                continue;
            }
        }
        if !trimmed.is_empty() {
            match f.kind {
                FieldKind::Number => {
                    if trimmed.parse::<f64>().is_err() {
                        errors.insert(f.key.clone(), "Enter a valid number.".to_owned());
                    }
                }
                FieldKind::Text if f.raw_type.eq_ignore_ascii_case("email") => {
                    if !trimmed.contains('@') || !trimmed.contains('.') {
                        errors.insert(f.key.clone(), "Enter a valid email address.".to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    errors
}

// ---------------------------------------------------------------------------
// Transient UI state (revealed password keys, validation errors, busy, outcome)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct FormUiState {
    revealed_passwords: BTreeSet<String>,
    field_errors: BTreeMap<String, String>,
    busy: bool,
    rpc_error: Option<String>,
    outcome: Option<ElementFormOutcome>,
    host_snapshot: String,
}

thread_local! {
    static FORM_UI: RefCell<BTreeMap<String, FormUiState>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn read_form_ui(form_id: &str) -> FormUiState {
    FORM_UI.with(|m| m.borrow().get(form_id).cloned().unwrap_or_default())
}

fn update_form_ui(form_id: &str, f: impl FnOnce(&mut FormUiState)) {
    FORM_UI.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(form_id.to_owned()).or_default();
        f(entry);
    });
}

fn set_field_value(s: &mut State, form_id: &str, field_key: &str, value: String) {
    if let Some(form) = s.session.forms.get_mut(form_id) {
        form.values
            .insert(field_key.to_owned(), Value::String(value));
    }
    update_form_ui(form_id, |u| {
        u.field_errors.remove(field_key);
        u.rpc_error = None;
    });
}

fn submit_form(s: &mut State, tx: &mut Tx, form_id: String, host: String) {
    let Some(form) = s.session.forms.get(&form_id).cloned() else {
        return;
    };
    let fields = parse_form_fields(&form.schema);
    let errors = validate_fields(&fields, &form);
    if !errors.is_empty() {
        update_form_ui(&form_id, |u| {
            u.field_errors = errors;
        });
        tx.instant();
        return;
    }

    let mut values: BTreeMap<String, String> = BTreeMap::new();
    for f in &fields {
        values.insert(f.key.clone(), field_string_value(&form, &f.key));
    }

    update_form_ui(&form_id, |u| {
        u.busy = true;
        u.rpc_error = None;
        u.host_snapshot = host;
    });
    tx.instant();

    let fid = form_id.clone();
    let sid = Some(form.session_id.clone());
    s.rpc.call::<methods::AnswerElementForm>(
        (form_id, ElementFormAnswer::Submit { values }, sid),
        move |s, res, tx| {
            match res {
                Ok(_) => {
                    s.session.forms.remove(&fid);
                    update_form_ui(&fid, |u| {
                        u.busy = false;
                        u.outcome = Some(ElementFormOutcome::Submitted);
                        u.rpc_error = None;
                    });
                }
                Err(err) => {
                    update_form_ui(&fid, |u| {
                        u.busy = false;
                        u.rpc_error = Some(err.message);
                    });
                }
            }
            tx.instant();
        },
    );
}

fn cancel_form(s: &mut State, tx: &mut Tx, form_id: String, session_id: String, host: String) {
    update_form_ui(&form_id, |u| {
        u.busy = true;
        u.rpc_error = None;
        u.host_snapshot = host;
    });
    tx.instant();

    let fid = form_id.clone();
    s.rpc.call::<methods::AnswerElementForm>(
        (form_id, ElementFormAnswer::Cancel {}, Some(session_id)),
        move |s, res, tx| {
            match res {
                Ok(_) => {
                    s.session.forms.remove(&fid);
                    update_form_ui(&fid, |u| {
                        u.busy = false;
                        u.outcome = Some(ElementFormOutcome::Cancelled);
                        u.rpc_error = None;
                    });
                }
                Err(err) => {
                    update_form_ui(&fid, |u| {
                        u.busy = false;
                        u.rpc_error = Some(err.message);
                    });
                }
            }
            tx.instant();
        },
    );
}

// ---------------------------------------------------------------------------
// Frozen view seam
// ---------------------------------------------------------------------------

/// Frozen seam: render an `ElementFormCard` for `form_id`.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    form_id: &str,
    from: Option<&str>,
) -> El {
    let t = tok(cx);
    let ui = read_form_ui(form_id);
    let card_key = format!("element-form:{form_id}");

    let Some(form) = s.session.forms.get(form_id) else {
        let outcome = ui.outcome.unwrap_or(ElementFormOutcome::Submitted);
        let (icon, color) = match outcome {
            ElementFormOutcome::Submitted => {
                (icons::check_circle_2(14.0, t.status_success_fg), t.status_success_fg)
            }
            ElementFormOutcome::Cancelled => (icons::ban(14.0, t.fg_tertiary), t.fg_secondary),
            ElementFormOutcome::Stale | ElementFormOutcome::Timeout => (
                icons::alert_triangle(14.0, t.status_warning_fg),
                t.status_warning_fg,
            ),
        };
        return row()
            .key(card_key)
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(sp(3.0))
            .py(sp(2.0))
            .radius(radius::MD)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(icon.shrink_by(0.0))
            .child(
                text(outcome_text(outcome, &ui.host_snapshot))
                    .font(text_xs(weight::NORMAL))
                    .color(color)
                    .min_w(0.0)
                    .grow(1.0)
                    .wrap(),
            );
    };

    let origin_raw = form
        .schema
        .get("origin")
        .and_then(Value::as_str)
        .unwrap_or("");
    let action_origin_raw = form
        .schema
        .get("action_origin")
        .or_else(|| form.schema.get("actionOrigin"))
        .and_then(Value::as_str);
    let source_raw = form.schema.get("source").and_then(Value::as_str);
    let (is_https, host) = origin_label(origin_raw);
    let cross_origin = action_origin_raw
        .filter(|ao| !ao.is_empty() && *ao != origin_raw)
        .map(|ao| origin_label(ao).1);

    let fields = parse_form_fields(&form.schema);
    let disabled = ctx.read_only || ui.busy;

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_strong)
        .clip_rounded(radius::MD);

    // 1. Header: lock icon + origin + title + source + optional `from` badge.
    let mut top_row = row()
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .min_w(0.0)
        .child(if is_https {
            icons::lock(13.0, t.status_success_fg).shrink_by(0.0)
        } else {
            icons::lock_open(13.0, t.status_warning_fg).shrink_by(0.0)
        });

    if !host.is_empty() {
        top_row = top_row.child(
            text(host.clone())
                .font(text_xs_mono(weight::SEMIBOLD))
                .color(t.fg_primary),
        );
    }

    top_row = top_row.child(
        el()
            .px(6.0)
            .py(1.0)
            .radius(radius::FULL)
            .fill(t.bg_layer_2)
            .child(
                text(source_label(source_raw))
                    .font(text_px(10.0, 14.0, weight::NORMAL))
                    .color(t.fg_secondary),
            ),
    );

    if let Some(origin_from) = from.filter(|f| !f.trim().is_empty()) {
        top_row = top_row.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(icons::users(10.5, t.fg_tertiary))
                .child(
                    text(format!("from {origin_from}"))
                        .font(text_px(10.0, 14.0, weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    }

    let mut header = col()
        .w_full()
        .min_w(0.0)
        .px(sp(3.5))
        .py(sp(2.5))
        .gap(3.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(top_row);

    if !form.title.trim().is_empty() {
        header = header.child(
            text(form.title.clone())
                .font(text_px(13.0, 18.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .w_full()
                .wrap(),
        );
    }
    card = card.child(header);

    // 2. Cross-origin warning banner when `action_origin != origin`.
    if let Some(ref target_host) = cross_origin {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(sp(3.5))
                .py(6.0)
                .fill(t.status_warning_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.status_warning_border.alpha(0.35))
                .child(icons::alert_triangle(13.0, t.status_warning_fg).shrink_by(0.0))
                .child(
                    text(format!("This form submits to a different host: {target_host}"))
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.status_warning_fg)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    // 3. Dynamic form fields body.
    let mut body = col()
        .w_full()
        .min_w(0.0)
        .px(sp(3.5))
        .py(sp(3.0))
        .gap(10.0);

    if fields.is_empty() {
        body = body.child(
            text("No editable fields in this form.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    } else {
        for field in &fields {
            let val = field_string_value(form, &field.key);
            let err = ui.field_errors.get(&field.key).map(String::as_str);
            let revealed = ui.revealed_passwords.contains(&field.key);
            body = body.child(render_form_field(
                s,
                cx,
                &card_key,
                form_id,
                &host,
                field,
                &val,
                err,
                revealed,
                disabled,
            ));
        }
    }

    if let Some(ref rpc_err) = ui.rpc_error {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.status_danger_bg)
                .child(icons::alert_circle(13.0, t.status_danger_fg).shrink_by(0.0))
                .child(
                    text(rpc_err.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    card = card.child(body);

    // 4. Footer: privacy note + Cancel + Submit to <host>.
    let fid_cancel = form_id.to_owned();
    let sid_cancel = form.session_id.clone();
    let host_cancel = host.clone();
    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("{card_key}/cancel"))
            .disabled(disabled),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        cancel_form(
            s,
            tx,
            fid_cancel.clone(),
            sid_cancel.clone(),
            host_cancel.clone(),
        );
    });

    let submit_host = cross_origin.clone().unwrap_or_else(|| host.clone());
    let submit_label = if ui.busy {
        "Submitting…".to_owned()
    } else if submit_host.is_empty() {
        "Submit".to_owned()
    } else {
        format!("Submit to {submit_host}")
    };
    let fid_submit = form_id.to_owned();
    let host_submit = submit_host;
    let submit_btn = button_with(
        cx,
        submit_label,
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key(format!("{card_key}/submit"))
            .disabled(disabled)
            .default_button(!disabled),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        submit_form(s, tx, fid_submit.clone(), host_submit.clone());
    });

    card.child(
        row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .flex_wrap()
            .px(sp(3.5))
            .py(sp(2.5))
            .fill(t.bg_page.alpha(0.35))
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .child(
                row()
                    .items_center()
                    .gap(5.0)
                    .min_w(0.0)
                    .child(icons::shield(12.0, t.fg_tertiary).shrink_by(0.0))
                    .child(
                        text("The agent never sees what you type")
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.fg_tertiary)
                            .wrap(),
                    ),
            )
            .child(
                row()
                    .items_center()
                    .gap(8.0)
                    .shrink_by(0.0)
                    .child(cancel_btn)
                    .child(submit_btn),
            ),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_form_field(
    s: &State,
    cx: &mut Cx<State>,
    card_key: &str,
    form_id: &str,
    host: &str,
    field: &ParsedFormField,
    value: &str,
    error: Option<&str>,
    revealed: bool,
    disabled: bool,
) -> El {
    let t = tok(cx);
    let fkey = format!("{card_key}/field/{}", field.key);
    let invalid = error.is_some();

    let label_row = row()
        .items_center()
        .gap(3.0)
        .child(
            text(field.label.clone())
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary),
        )
        .child(if field.required {
            text("*")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.status_danger_fg)
        } else {
            el().size(0.0, 0.0)
        });

    let control = match field.kind {
        FieldKind::Checkbox => {
            let checked = value.eq_ignore_ascii_case("true");
            let fid = form_id.to_owned();
            let k = field.key.clone();
            let next_val = if checked { "" } else { "true" };
            let box_el = el()
                .size(15.0, 15.0)
                .radius(4.0)
                .fill(if checked { t.primary } else { t.bg_page })
                .border(
                    1.0,
                    if invalid {
                        t.status_danger_border
                    } else if checked {
                        t.primary
                    } else {
                        t.border_strong
                    },
                )
                .items_center()
                .justify_center()
                .shrink_by(0.0)
                .child(if checked {
                    icons::check(11.0, t.primary_foreground)
                } else {
                    el().size(0.0, 0.0)
                });

            let mut r = row()
                .key(format!("{fkey}/checkbox"))
                .items_center()
                .gap(8.0)
                .cursor(if disabled {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                })
                .focusable(!disabled)
                .press_on_return()
                .label(field.label.clone())
                .child(box_el)
                .child(label_row);

            if !disabled {
                r = r.on_press(move |s: &mut State, tx: &mut Tx| {
                    set_field_value(s, &fid, &k, next_val.to_owned());
                    tx.instant();
                });
            }
            return {
                let mut wrap = col().key(fkey).w_full().min_w(0.0).gap(3.0).child(r);
                if let Some(err) = error {
                    wrap = wrap.child(
                        text(err.to_owned())
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.status_danger_fg),
                    );
                }
                wrap
            };
        }

        FieldKind::Select => {
            let entries: Vec<SelectEntry> = field
                .options
                .iter()
                .map(|(v, lbl)| SelectEntry::Option(SelectOption::new(v.clone(), lbl.clone())))
                .collect();
            let fid = form_id.to_owned();
            let k = field.key.clone();
            let current = if value.is_empty() { None } else { Some(value) };
            let props = SelectProps::default()
                .size(SelectSize::Sm)
                .placeholder(
                    field
                        .placeholder
                        .clone()
                        .unwrap_or_else(|| "Select an option…".to_owned()),
                )
                .disabled(disabled)
                .invalid(invalid);
            select_with(
                s,
                cx,
                format!("{fkey}/select"),
                current,
                entries,
                props,
                move |s: &mut State, chosen: String, tx: &mut Tx| {
                    set_field_value(s, &fid, &k, chosen);
                    tx.instant();
                },
            )
        }

        FieldKind::Radio => {
            let mut radios = col().w_full().min_w(0.0).gap(4.0);
            for (idx, (v, lbl)) in field.options.iter().enumerate() {
                let selected = value == v;
                let fid = form_id.to_owned();
                let k = field.key.clone();
                let chosen = v.clone();
                let mut opt_row = row()
                    .key(format!("{fkey}/radio/{idx}"))
                    .items_center()
                    .gap(8.0)
                    .px(8.0)
                    .py(5.0)
                    .radius(radius::SM)
                    .fill(if selected {
                        t.bg_layer_2.alpha(0.65)
                    } else {
                        t.bg_page.alpha(0.5)
                    })
                    .border(
                        1.0,
                        if selected {
                            t.fg_accent.alpha(0.6)
                        } else {
                            t.border_subtle
                        },
                    )
                    .cursor(if disabled {
                        Cursor::Default
                    } else {
                        Cursor::Pointer
                    })
                    .focusable(!disabled)
                    .press_on_return()
                    .child(
                        el().size(14.0, 14.0)
                            .radius(radius::FULL)
                            .fill(t.bg_page)
                            .border(
                                if selected { 4.0 } else { 1.5 },
                                if selected {
                                    t.fg_accent
                                } else {
                                    t.border_strong
                                },
                            )
                            .shrink_by(0.0),
                    )
                    .child(
                        text(lbl.clone())
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_primary)
                            .min_w(0.0)
                            .grow(1.0)
                            .wrap(),
                    );
                if !disabled {
                    opt_row = opt_row.on_press(move |s: &mut State, tx: &mut Tx| {
                        set_field_value(s, &fid, &k, chosen.clone());
                        tx.instant();
                    });
                }
                radios = radios.child(opt_row);
            }
            radios
        }

        FieldKind::Text | FieldKind::Password | FieldKind::Textarea | FieldKind::Number | FieldKind::Date => {
            let is_password = field.kind == FieldKind::Password;
            let is_multiline = field.kind == FieldKind::Textarea;
            let input_key = format!("{fkey}/input");
            let empty = value.is_empty();
            let placeholder = field.placeholder.clone().unwrap_or_else(|| match field.kind {
                FieldKind::Date => "YYYY-MM-DD".to_owned(),
                FieldKind::Number => "0".to_owned(),
                FieldKind::Password => "••••••••".to_owned(),
                _ => String::new(),
            });
            let shown = if empty {
                placeholder
            } else if is_password && !revealed {
                "•".repeat(value.chars().count())
            } else {
                value.to_owned()
            };

            let ik_focus = input_key.clone();
            let fid_paste = form_id.to_owned();
            let k_paste = field.key.clone();
            let fid_key = form_id.to_owned();
            let k_key = field.key.clone();
            let host_key = host.to_owned();
            let is_num = field.kind == FieldKind::Number;

            let mut text_box = row()
                .key(input_key)
                .min_w(0.0)
                .grow(1.0)
                .min_h(if is_multiline { 64.0 } else { 32.0 })
                .items_center()
                .px(10.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.bg_page)
                .border(
                    1.0,
                    if invalid {
                        t.status_danger_border
                    } else {
                        t.border_default
                    },
                )
                .focus_border(if invalid {
                    t.status_danger_border
                } else {
                    t.fg_accent
                })
                .focus_ring(
                    2.0,
                    0.0,
                    if invalid {
                        t.status_danger_border.alpha(0.3)
                    } else {
                        t.fg_accent.alpha(0.3)
                    },
                )
                .focus_ring_always()
                .focusable(!disabled)
                .cursor(if disabled {
                    Cursor::Default
                } else {
                    Cursor::Text
                })
                .label(field.label.clone())
                .child(
                    text(shown)
                        .font(if is_password && !revealed && !empty {
                            text_xs_mono(weight::NORMAL)
                        } else {
                            text_xs(weight::NORMAL)
                        })
                        .color(if empty { t.fg_tertiary } else { t.fg_primary })
                        .w_full()
                        .wrap(),
                );

            if !disabled {
                text_box = text_box
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        tx.focus(ik_focus.clone(), true);
                    })
                    .on_paste(move |s: &mut State, pasted: &str, tx: &mut Tx| {
                        let clean = if is_multiline {
                            pasted.to_owned()
                        } else {
                            pasted.replace(['\r', '\n'], "")
                        };
                        let mut cur = s
                            .session
                            .forms
                            .get(&fid_paste)
                            .map(|f| field_string_value(f, &k_paste))
                            .unwrap_or_default();
                        cur.push_str(&clean);
                        set_field_value(s, &fid_paste, &k_paste, cur);
                        tx.instant();
                    })
                    .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                        let mut cur = s
                            .session
                            .forms
                            .get(&fid_key)
                            .map(|f| field_string_value(f, &k_key))
                            .unwrap_or_default();
                        match &ev.key {
                            Key::Enter => {
                                if is_multiline && ev.mods.shift {
                                    cur.push('\n');
                                    set_field_value(s, &fid_key, &k_key, cur);
                                    tx.instant();
                                    true
                                } else if is_multiline {
                                    cur.push('\n');
                                    set_field_value(s, &fid_key, &k_key, cur);
                                    tx.instant();
                                    true
                                } else {
                                    submit_form(s, tx, fid_key.clone(), host_key.clone());
                                    true
                                }
                            }
                            Key::Backspace => {
                                if ev.mods.cmd {
                                    cur.clear();
                                } else {
                                    cur.pop();
                                }
                                set_field_value(s, &fid_key, &k_key, cur);
                                tx.instant();
                                true
                            }
                            Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                                if is_num
                                    && !ch.chars().all(|c| {
                                        c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')
                                    })
                                {
                                    return true;
                                }
                                cur.push_str(ch);
                                set_field_value(s, &fid_key, &k_key, cur);
                                tx.instant();
                                true
                            }
                            _ => false,
                        }
                    });
            }

            if is_password {
                let fid_eye = form_id.to_owned();
                let k_eye = field.key.clone();
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .child(text_box)
                    .child(
                        button_with(
                            cx,
                            if revealed {
                                icons::eye_off(14.0, t.fg_secondary)
                            } else {
                                icons::eye(14.0, t.fg_secondary)
                            },
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                                .key(format!("{fkey}/eye"))
                                .disabled(disabled)
                                .a11y_label(if revealed {
                                    "Hide password"
                                } else {
                                    "Show password"
                                }),
                        )
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            update_form_ui(&fid_eye, |u| {
                                if !u.revealed_passwords.remove(&k_eye) {
                                    u.revealed_passwords.insert(k_eye.clone());
                                }
                            });
                            tx.instant();
                        }),
                    )
            } else {
                text_box
            }
        }
    };

    let mut out = col()
        .key(fkey)
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(label_row)
        .child(control);

    if let Some(err) = error {
        out = out.child(
            text(err.to_owned())
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.status_danger_fg),
        );
    }

    out
}
