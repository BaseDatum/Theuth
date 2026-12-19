//! OpenUI Deck section renderer (`SectionKind::Openui`).
//!
//! Ported from `crates/desktop/ui/src/components/decks/DeckOpenUISection.tsx`.
//!
//! Pipeline:
//! 1. Static policy analysis via [`crate::deck::openui_provider::analyze_deck_openui_source`]
//!    against the Deck's approved `active_script.declared_actions` (enforcing the 64 KiB cap,
//!    password-input refusal, mutating-Query rejection, polling-action rejection, and unknown
//!    tool rejection).
//! 2. Inline `OpenUI section validation failed` error card when static validation fails, with
//!    every diagnostic code + statement + message and a collapsible `Show source` disclosure.
//! 3. External image URL policy enforcement via [`crate::deck::openui_library::sanitize_openui_images`],
//!    displaying a quiet `BlockedImageNotice` when external image URLs were stripped.
//! 4. Live binding interpolation substituting `$deck_data.<path>` and `$deck_status.<path>`
//!    expressions from the section's `data_key` slice and Deck runtime status, plus any cached
//!    results of approved action queries.
//! 5. Component tree rendering via `crate::session::surface::openui::view_openui_fence`, paired
//!    with an interactive Deck action bar for every declared `Mutation(...)` / non-synthetic
//!    `Query(...)` binding wired to `openui_provider::dispatch_deck_openui_tool` -> `DeckInteract`.
//! 6. Runtime warning banner (`OpenUI render warning`) whenever a tool dispatch or parse error
//!    occurs, with a dismiss action.

use std::cell::RefCell;
use std::collections::BTreeMap;

use rune::{Align, Cursor, Cx, El, col, el, row, text};
use serde_json::Value;

use crate::app::State;
use crate::deck::openui_library::{
    format_binding_value, resolve_binding, sanitize_openui_images, view_blocked_image_notice,
};
use crate::deck::openui_provider::{
    DECK_DATA_TOOL, DECK_STATUS_TOOL, OpenUiBindingKind, OpenUiDeckCtx,
    analyze_deck_openui_source, build_deck_status_value, dispatch_deck_openui_tool,
};
use crate::icons;
use crate::session::surface::openui;
use crate::theme::{text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::types::DeckSection;

#[derive(Clone, Debug, Default)]
struct OpenUiRuntimeState {
    generation: u64,
    last_signature: String,
    runtime_errors: Vec<String>,
    running_stmt: Option<String>,
    last_results: BTreeMap<String, Result<Value, String>>,
}

thread_local! {
    static OPENUI_STATE: RefCell<BTreeMap<(String, String), OpenUiRuntimeState>> =
        RefCell::new(BTreeMap::new());
}

fn bump_ui_rev(s: &mut State, key: &str) {
    let next = s.ui.highlighted_index(key).wrapping_add(1);
    s.ui.set_highlighted_index(key.to_owned(), next);
}

/// Substitute `$deck_data.foo.bar`, `$deck_status.state`, and `{{path|default}}` references
/// inside OpenUI source text with resolved values from the current live frame and runtime status.
fn substitute_deck_bindings(
    source: &str,
    deck_data: Option<&Value>,
    deck_status: &Value,
    cached_results: &BTreeMap<String, Result<Value, String>>,
) -> String {
    let mut lines_out = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        // Keep Query/Mutation declarations intact except strip them from the visual AST passed
        // to `view_openui_fence` so they don't render as unknown component calls.
        if let Some((lhs, rhs)) = trimmed.split_once('=')
            && !rhs.starts_with('=')
        {
            let rhs_t = rhs.trim();
            if rhs_t.starts_with("Query(") || rhs_t.starts_with("Mutation(") {
                let _ = lhs;
                continue;
            }
        }
        let with_deck_data = replace_var_refs(line, "$deck_data", deck_data);
        let with_status = replace_var_refs(&with_deck_data, "$deck_status", Some(deck_status));
        let mut cur = with_status;
        for (stmt_id, res) in cached_results {
            if let Ok(val) = res {
                let var = if stmt_id.starts_with('$') {
                    stmt_id.clone()
                } else {
                    format!("${stmt_id}")
                };
                cur = replace_var_refs(&cur, &var, Some(val));
            }
        }
        lines_out.push(cur);
    }
    lines_out.join("\n")
}

fn replace_var_refs(line: &str, prefix: &str, root: Option<&Value>) -> String {
    if !line.contains(prefix) {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;

    while i < n {
        if line[i..].starts_with(prefix) {
            let after_prefix = i + prefix.len();
            // Ensure we aren't in the middle of a longer identifier like `$deck_data_extra`.
            if after_prefix < n
                && (bytes[after_prefix].is_ascii_alphanumeric() || bytes[after_prefix] == b'_')
            {
                out.push_str(prefix);
                i = after_prefix;
                continue;
            }
            // Collect optional `.foo.bar[0]` path suffix.
            let mut end = after_prefix;
            while end < n {
                let b = bytes[end];
                if b == b'.'
                    || b == b'['
                    || b == b']'
                    || b.is_ascii_alphanumeric()
                    || b == b'_'
                {
                    end += 1;
                } else {
                    break;
                }
            }
            let path = line[after_prefix..end].trim_start_matches('.');
            let resolved = resolve_binding(root, path);
            if let Some(val) = resolved {
                let rendered = format_binding_value(&val);
                // If already inside quotes, emit plain string; otherwise quote string scalars.
                let prev_is_quote = i > 0 && matches!(bytes[i - 1], b'"' | b'\'');
                if prev_is_quote {
                    out.push_str(&rendered.replace('"', "\\\""));
                } else {
                    match val {
                        Value::Number(_) | Value::Bool(_) => out.push_str(&rendered),
                        Value::Null => out.push_str("\"—\""),
                        Value::String(_) => {
                            out.push_str(&serde_json::to_string(&rendered).unwrap_or_else(|_| "\"\"".to_owned()));
                        }
                        other => {
                            out.push_str(&serde_json::to_string(&other).unwrap_or_else(|_| "null".to_owned()));
                        }
                    }
                }
            } else {
                out.push_str("\"—\"");
            }
            i = end;
        } else {
            let ch = line[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Frozen seam (`CONTRACT.md`): render a `SectionKind::Openui` section with static policy
/// validation, live data binding resolution, image policy enforcement, and interactive action
/// dispatch routed to `DeckInteract`.
pub fn view(s: &State, cx: &mut Cx<State>, deck_id: &str, section: &DeckSection) -> El {
    let t = tok(cx);
    let rev_key = format!("deck:openui:rev:{deck_id}:{}", section.id);
    let _rev = s.ui.highlighted_index(&rev_key);

    let entry = s.deck.open.get(deck_id);
    let detail = entry.and_then(|e| e.detail.as_ref());
    let active_script = detail.and_then(|d| d.active_script.as_ref());
    let active_rev = active_script.map(|sc| sc.rev).unwrap_or(0);
    let pinned = entry.is_some_and(|e| e.selected_snapshot_id.is_some());
    let session_id = detail
        .map(|d| d.runtime.session_id.clone())
        .unwrap_or_default();

    // Maintain stable generation across `(source, data_key, active_script.rev)`.
    let sig = format!(
        "{}:{}:{}",
        section.rev,
        section.data_key.as_deref().unwrap_or(""),
        active_rev
    );
    let mount_key = (deck_id.to_owned(), section.id.clone());
    let (generation, runtime_errors, running_stmt, cached_results) = OPENUI_STATE.with(|map| {
        let mut m = map.borrow_mut();
        let st = m.entry(mount_key.clone()).or_default();
        if st.last_signature != sig {
            st.last_signature = sig;
            st.generation = st.generation.wrapping_add(1);
            st.runtime_errors.clear();
            st.running_stmt = None;
        }
        (
            st.generation,
            st.runtime_errors.clone(),
            st.running_stmt.clone(),
            st.last_results.clone(),
        )
    });

    // 1. Static policy analysis.
    let analysis = analyze_deck_openui_source(&section.content, active_script);
    if !analysis.ok {
        return render_validation_error_card(
            s,
            cx,
            &format!("deck/openui-val-err/{deck_id}/{}", section.id),
            &analysis.diagnostics,
            &section.content,
        );
    }

    // 2. Resolve live frame slice + status.
    let raw_data = entry.and_then(|e| {
        e.live_data
            .as_ref()
            .or_else(|| e.detail.as_ref().and_then(|d| d.live_frame.as_ref()).map(|f| &f.data))
            .or_else(|| e.detail.as_ref().and_then(|d| d.last_snapshot.as_ref()).map(|sn| &sn.data))
    });
    let section_data = if let Some(dk) = section.data_key.as_deref().filter(|k| !k.trim().is_empty())
    {
        resolve_binding(raw_data, dk)
    } else {
        raw_data.cloned()
    };
    let deck_status = build_deck_status_value(s, deck_id);

    // 3. Enforce external image URL policy + bind `$deck_data` / `$deck_status`.
    let (sanitized_src, blocked_images) = sanitize_openui_images(&analysis.effective_source);
    let bound_src = substitute_deck_bindings(
        &sanitized_src,
        section_data.as_ref(),
        &deck_status,
        &cached_results,
    );

    let mut root = col()
        .key(format!("deck/openui/{deck_id}/{}", section.id))
        .w_full()
        .min_w(0.0)
        .gap(8.0);

    // Runtime warning card (dismissible) if any action/render error occurred.
    if !runtime_errors.is_empty() {
        let mk_clear = mount_key.clone();
        let rk_clear = rev_key.clone();
        let mut lines = col().grow(1.0).min_w(0.0).gap(2.0);
        for (i, err) in runtime_errors.iter().enumerate() {
            lines = lines.child(
                text(err.clone())
                    .key(format!("deck/openui-rterr/{deck_id}/{}/{i}", section.id))
                    .font(text_xs(weight::NORMAL))
                    .color(t.status_warning_fg)
                    .wrap(),
            );
        }
        root = root.child(
            row()
                .key(format!("deck/openui-rt-banner/{deck_id}/{}", section.id))
                .w_full()
                .min_w(0.0)
                .items(Align::Start)
                .gap(8.0)
                .pad_xy(10.0, 8.0)
                .radius(6.0)
                .bg(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::render(&icons::raw::TRIANGLE_ALERT, 14.0, t.status_warning_fg))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text("OpenUI render warning")
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.status_warning_fg),
                        )
                        .child(lines),
                )
                .child(
                    el()
                        .key(format!("deck/openui-rt-dismiss/{deck_id}/{}", section.id))
                        .pad_xy(4.0, 4.0)
                        .radius(4.0)
                        .cursor(Cursor::Pointer)
                        .bg_hover(t.status_warning_border.alpha(0.3))
                        .press_on_return()
                        .a11y_label("Dismiss OpenUI warning")
                        .on_press(move |st: &mut State, _tx| {
                            OPENUI_STATE.with(|map| {
                                if let Some(entry) = map.borrow_mut().get_mut(&mk_clear) {
                                    entry.runtime_errors.clear();
                                }
                            });
                            bump_ui_rev(st, &rk_clear);
                        })
                        .child(icons::render(&icons::raw::X, 12.0, t.status_warning_fg)),
                ),
        );
    }

    if blocked_images > 0 {
        root = root.child(view_blocked_image_notice(
            cx,
            &format!("deck/openui-img-blocked/{deck_id}/{}", section.id),
            blocked_images,
        ));
    }

    // 4. Delegate visual rendering to the shared OpenUI engine (`crate::session::surface::openui`).
    if !bound_src.trim().is_empty() {
        let rendered = openui::view_openui_fence(
            s,
            cx,
            &format!("deck/openui-fence/{deck_id}/{}/g{generation}", section.id),
            &bound_src,
            false,
            &session_id,
        );
        root = root.child(rendered);
    }

    // 5. Interactive Deck action strip for every approved non-synthetic Query/Mutation binding so
    //    buttons/actions dispatch directly to `openui_provider::dispatch_deck_openui_tool` -> `DeckInteract`.
    let action_bindings: Vec<_> = analysis
        .bindings
        .iter()
        .filter(|b| b.tool != DECK_DATA_TOOL && b.tool != DECK_STATUS_TOOL)
        .collect();

    if !action_bindings.is_empty() {
        let mut strip = row()
            .key(format!("deck/openui-actions/{deck_id}/{}", section.id))
            .w_full()
            .min_w(0.0)
            .wrap()
            .items(Align::Center)
            .gap(6.0)
            .pad_top(4.0);

        for b in action_bindings {
            let is_running = running_stmt.as_deref() == Some(b.statement_id.as_str());
            let is_mutation = b.kind == OpenUiBindingKind::Mutation;
            let disabled = pinned || is_running || active_script.is_none();
            let label = if is_running {
                format!("Running {}…", b.tool)
            } else if is_mutation {
                format!("Run {}", b.tool)
            } else {
                format!("Refresh {}", b.tool)
            };

            let ctx_call = OpenUiDeckCtx::new(deck_id, &section.id);
            let stmt_call = b.statement_id.clone();
            let tool_call = b.tool.clone();
            let args_call = b.args_preview.clone();
            let mk_call = mount_key.clone();
            let rk_call = rev_key.clone();

            let btn = button_with(
                cx,
                label,
                ButtonProps::new(
                    if is_mutation {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Outline
                    },
                    ButtonSize::Xs,
                )
                .key(format!(
                    "deck/openui-act/{deck_id}/{}/{}",
                    section.id, b.statement_id
                ))
                .disabled(disabled),
            )
            .on_press(move |st: &mut State, _tx| {
                OPENUI_STATE.with(|map| {
                    let mut m = map.borrow_mut();
                    let entry = m.entry(mk_call.clone()).or_default();
                    entry.running_stmt = Some(stmt_call.clone());
                });
                bump_ui_rev(st, &rk_call);

                let mk_done = mk_call.clone();
                let rk_done = rk_call.clone();
                let stmt_done = stmt_call.clone();
                dispatch_deck_openui_tool(
                    st,
                    &ctx_call,
                    &stmt_call,
                    &tool_call,
                    args_call.clone(),
                    generation,
                    move |st2, res| {
                        OPENUI_STATE.with(|map| {
                            let mut m = map.borrow_mut();
                            let entry = m.entry(mk_done).or_default();
                            entry.running_stmt = None;
                            if let Err(err) = &res {
                                entry.runtime_errors.push(err.clone());
                            }
                            entry.last_results.insert(stmt_done, res);
                        });
                        bump_ui_rev(st2, &rk_done);
                    },
                );
            });

            strip = strip.child(btn);

            if let Some(res) = cached_results.get(&b.statement_id) {
                let (badge_txt, badge_col) = match res {
                    Ok(_) => ("ok", t.status_success_fg),
                    Err(_) => ("failed", t.destructive),
                };
                strip = strip.child(
                    text(badge_txt)
                        .key(format!(
                            "deck/openui-act-res/{deck_id}/{}/{}",
                            section.id, b.statement_id
                        ))
                        .font(text_xs(weight::MEDIUM))
                        .color(badge_col),
                );
            }
        }

        root = root.child(strip);
    }

    root
}

fn render_validation_error_card(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    diagnostics: &[crate::deck::openui_provider::DeckOpenUiDiagnostic],
    raw_source: &str,
) -> El {
    let t = tok(cx);
    let src_key = format!("{key}/show-src");
    let show_src = s.ui.is_open(&src_key);
    let tk = src_key.clone();

    let mut diag_list = col().w_full().min_w(0.0).gap(4.0);
    for (i, d) in diagnostics.iter().enumerate() {
        let prefix = match &d.statement {
            Some(st) => format!("[{}] {}: ", d.code, st),
            None => format!("[{}] ", d.code),
        };
        diag_list = diag_list.child(
            text(format!("{prefix}{}", d.message))
                .key(format!("{key}/diag/{i}"))
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );
    }

    let toggle = row()
        .key(format!("{key}/toggle"))
        .items(Align::Center)
        .gap(4.0)
        .pad_xy(6.0, 2.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .bg_hover(t.destructive.alpha(0.12))
        .press_on_return()
        .on_press(move |st: &mut State, _tx| {
            st.ui.toggle(&tk);
        })
        .child(icons::render(&icons::raw::CODE, 11.0, t.destructive))
        .child(
            text(if show_src { "Hide source" } else { "Show source" })
                .font(text_xs(weight::MEDIUM))
                .color(t.destructive),
        );

    let mut card = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .pad(10.0)
        .radius(6.0)
        .bg(t.destructive.alpha(0.06))
        .border(1.0, t.destructive.alpha(0.28))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items(Align::Center)
                .gap(6.0)
                .child(icons::render(&icons::raw::SHIELD_ALERT, 14.0, t.destructive))
                .child(
                    text("OpenUI section validation failed")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.destructive)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(toggle),
        )
        .child(diag_list);

    if show_src {
        card = card.child(
            el()
                .key(format!("{key}/raw"))
                .w_full()
                .min_w(0.0)
                .pad(8.0)
                .radius(4.0)
                .bg(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(
                    text(raw_source)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                ),
        );
    }

    card
}
