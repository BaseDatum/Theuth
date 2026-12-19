//! Interactive OpenUI App Host (`AppHost`).
//!
//! Ported from `crates/desktop/ui/src/components/apps/AppHost.tsx`.
//!
//! Handles the complete AppHost lifecycle:
//! - **Loading**: skeleton placeholder while `GetApp` hydrates the committed `AppDoc`.
//! - **Source fallback**: rendered when apps are disabled, `library_hash` does not match the
//!   client's OpenUI catalog, or `GetApp` failed, with an expandable `Source` disclosure.
//! - **Preview**: streaming/validating/applying patch indicator, merge error notice, and
//!   statement-in-progress tail while an app artifact is being authored.
//! - **Run**: live OpenUI tree via `crate::session::surface::openui::view_openui_fence`,
//!   offline/paused banner, version-switch banner, empty-root notice, render error banner,
//!   diagnostics banner, per-statement action `Strip` showing every mutation (with risk badge
//!   `read_only` / `mutating` / `destructive` and last status) and every non-healthy query
//!   (`Load` / `Refresh` / `Retry` wired to `AppCallTool`), plus a collapsible `Source` disclosure.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Align, Cursor, Cx, El, col, el, row, text};
use serde_json::{Map, Value};

use crate::app::State;
use crate::icons;
use crate::rpc::ConnState;
use crate::session::surface::openui;
use crate::theme::{text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::methods;
use crate::wire::types::{
    AppBinding, AppDoc, AppToolResult, CallArgs, CallStatus, Risk, Trigger,
};

static APP_INSTANCE_SEQ: AtomicU64 = AtomicU64::new(1);
static APP_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
struct AppHostEntry {
    instance_id: String,
    generation: u64,
    loading: bool,
    doc: Option<AppDoc>,
    load_error: Option<String>,
    /// Per-statement call results (`statement_id -> AppToolResult`).
    call_results: BTreeMap<String, AppToolResult>,
    /// Currently in-flight statement IDs.
    running_stmts: BTreeMap<String, String>,
    /// Render/runtime error message if OpenUI evaluation failed.
    render_error: Option<String>,
}

impl AppHostEntry {
    fn new(key: &str) -> Self {
        let seq = APP_INSTANCE_SEQ.fetch_add(1, Ordering::Relaxed);
        Self {
            instance_id: format!("app_{seq}_{}", sanitize_id(key)),
            generation: 1,
            loading: false,
            doc: None,
            load_error: None,
            call_results: BTreeMap::new(),
            running_stmts: BTreeMap::new(),
            render_error: None,
        }
    }
}

thread_local! {
    static APP_HOSTS: RefCell<BTreeMap<String, AppHostEntry>> = RefCell::new(BTreeMap::new());
}

fn sanitize_id(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(20)
        .collect()
}

fn next_req_id(stmt_id: &str) -> String {
    let seq = APP_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("areq_{seq}_{}", sanitize_id(stmt_id))
}

fn bump_rev(s: &mut State, key: &str) {
    let next = s.ui.highlighted_index(key).wrapping_add(1);
    s.ui.set_highlighted_index(key.to_owned(), next);
}

/// Preview/streaming phase options matching `AppHost.tsx` props.
#[derive(Clone, Debug, Default)]
pub struct AppHostPreviewOpts {
    pub streaming: bool,
    pub applying_patch: bool,
    pub merge_error: Option<String>,
    pub draft_source: Option<String>,
    pub newer_version_available: bool,
    pub disabled: bool,
    pub expected_library_hash: Option<String>,
}

/// Frozen seam (`CONTRACT.md`): render an embedded interactive `AppHost` inside a Deck section.
pub fn view(s: &State, cx: &mut Cx<State>, deck_id: &str, section_id: &str) -> El {
    let entry = s.deck.open.get(deck_id);
    let detail = entry.and_then(|e| e.detail.as_ref());
    let session_id = detail.map(|d| d.runtime.session_id.clone());
    let section = detail.and_then(|d| d.doc.sections.iter().find(|sec| sec.id == section_id));

    // If the section carries an app record call ID in `data_key` or JSON content, hydrate it via
    // `GetApp`; otherwise render its inline content as an interactive preview/run host.
    let record_call_id = section
        .and_then(|sec| {
            sec.data_key
                .as_deref()
                .filter(|k| k.starts_with("app:") || k.starts_with("call_"))
                .map(|k| k.trim_start_matches("app:").to_owned())
                .or_else(|| {
                    serde_json::from_str::<Value>(&sec.content)
                        .ok()
                        .and_then(|v| {
                            v.get("record_call_id")
                                .or_else(|| v.get("call_id"))
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                })
        })
        .unwrap_or_else(|| format!("{deck_id}:{section_id}"));

    let fallback_source = section.map(|sec| sec.content.clone());
    view_app_host(
        s,
        cx,
        &format!("deck/app-host/{deck_id}/{section_id}"),
        &record_call_id,
        session_id.as_deref(),
        &AppHostPreviewOpts {
            draft_source: fallback_source,
            ..AppHostPreviewOpts::default()
        },
    )
}

/// Full `AppHost` renderer supporting committed `AppDoc` hydration (`GetApp`), `AppCallTool`,
/// `AppClose`, Preview streaming mode, Source fallback mode, and Run mode with per-statement
/// `Strip`.
pub fn view_app_host(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    record_call_id: &str,
    session_id: Option<&str>,
    opts: &AppHostPreviewOpts,
) -> El {
    let t = tok(cx);
    let rev_key = format!("app-host:rev:{key}");
    let _rev = s.ui.highlighted_index(&rev_key);
    let offline = !matches!(s.conn, ConnState::Connected);

    // 1. Disabled fallback -> Source view.
    if opts.disabled {
        return view_source_fallback(
            s,
            cx,
            key,
            "Interactive apps are disabled in this workspace.",
            opts.draft_source.as_deref().unwrap_or(""),
        );
    }

    // 2. Preview / streaming mode (while authoring or patching an app).
    if opts.streaming || opts.applying_patch {
        return view_preview_mode(
            s,
            cx,
            key,
            opts.draft_source.as_deref().unwrap_or(""),
            opts.applying_patch,
            opts.merge_error.as_deref(),
            session_id.unwrap_or(""),
        );
    }

    // 3. Look up or initialize local AppHost state.
    let snapshot = APP_HOSTS.with(|map| {
        let mut m = map.borrow_mut();
        m.entry(key.to_owned())
            .or_insert_with(|| AppHostEntry::new(key))
            .clone()
    });

    // If not yet fetched and we have a real record_call_id (no inline fallback), show Loading
    // skeleton with a Load/Retry button (and kick off fetch on demand when clicked or via helper).
    if snapshot.loading && snapshot.doc.is_none() {
        return view_loading_skeleton(cx, key);
    }

    if let Some(err) = &snapshot.load_error
        && snapshot.doc.is_none()
    {
        return view_error_with_retry(
            s,
            cx,
            key,
            record_call_id,
            session_id,
            err,
            opts.draft_source.as_deref().unwrap_or(""),
        );
    }

    // Resolve active source & bindings from committed `AppDoc` or inline draft.
    let (source, bindings, diagnostics, library_hash, has_committed_doc) =
        if let Some(doc) = &snapshot.doc {
            (
                doc.source.clone(),
                doc.bindings.clone(),
                doc.diagnostics.clone(),
                Some(doc.library_hash.clone()),
                true,
            )
        } else {
            (
                opts.draft_source.clone().unwrap_or_default(),
                Vec::new(),
                Vec::new(),
                None,
                false,
            )
        };

    // Incompatible library_hash -> refuse execution and fall back to Source view.
    if let (Some(expected), Some(actual)) = (&opts.expected_library_hash, &library_hash)
        && !expected.is_empty()
        && !actual.is_empty()
        && expected != actual
    {
        return view_source_fallback(
            s,
            cx,
            key,
            &format!(
                "App was published for OpenUI library {actual}, which differs from this client ({expected})."
            ),
            &source,
        );
    }

    let mut root = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(8.0);

    // Offline / paused banner.
    if offline {
        root = root.child(
            row()
                .key(format!("{key}/offline"))
                .w_full()
                .min_w(0.0)
                .items(Align::Center)
                .gap(6.0)
                .pad_xy(10.0, 6.0)
                .radius(6.0)
                .bg(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::render(&icons::raw::TRIANGLE_ALERT, 13.0, t.status_warning_fg))
                .child(
                    text("Engine disconnected — interactive app actions are paused until reconnected.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_warning_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    // Version-switch banner when a newer committed revision exists.
    if opts.newer_version_available {
        let k_reload = key.to_owned();
        let rc_reload = record_call_id.to_owned();
        let sess_reload = session_id.map(str::to_owned);
        let rk_reload = rev_key.clone();
        root = root.child(
            row()
                .key(format!("{key}/version-banner"))
                .w_full()
                .min_w(0.0)
                .items(Align::Center)
                .gap(8.0)
                .pad_xy(10.0, 6.0)
                .radius(6.0)
                .bg(t.status_info_bg)
                .border(1.0, t.status_info_border)
                .child(icons::render(&icons::raw::INFO, 13.0, t.status_info_fg))
                .child(
                    text("A newer revision of this app is available.")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.status_info_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    button_with(
                        cx,
                        "Switch to latest",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("{key}/switch-latest")),
                    )
                    .on_press(move |st: &mut State, _tx| {
                        load_app_doc(st, &k_reload, &rc_reload, sess_reload.as_deref(), &rk_reload);
                    }),
                ),
        );
    }

    // Load committed AppDoc button when hydrated lazily without auto-fetching during view().
    if !has_committed_doc && !record_call_id.contains(':') && source.trim().is_empty() {
        let k_load = key.to_owned();
        let rc_load = record_call_id.to_owned();
        let sess_load = session_id.map(str::to_owned);
        let rk_load = rev_key.clone();
        root = root.child(
            row()
                .key(format!("{key}/hydrate"))
                .w_full()
                .min_w(0.0)
                .items(Align::Center)
                .gap(8.0)
                .pad(10.0)
                .radius(6.0)
                .bg(t.bg_layer_2.alpha(0.5))
                .border(1.0, t.border_subtle)
                .child(
                    text("Interactive app ready to load.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    button_with(
                        cx,
                        "Load app",
                        ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
                            .key(format!("{key}/hydrate-btn")),
                    )
                    .on_press(move |st: &mut State, _tx| {
                        load_app_doc(st, &k_load, &rc_load, sess_load.as_deref(), &rk_load);
                    }),
                ),
        );
    }

    // Publish-time & live binding diagnostics banner.
    if !diagnostics.is_empty() {
        let mut diag_col = col().w_full().min_w(0.0).gap(3.0);
        for (i, d) in diagnostics.iter().enumerate() {
            let loc = if d.at.is_empty() {
                d.code.clone()
            } else {
                format!("{} ({})", d.at, d.code)
            };
            diag_col = diag_col.child(
                text(format!("{loc}: {}", d.message))
                    .key(format!("{key}/diag/{i}"))
                    .font(text_xs(weight::NORMAL))
                    .color(t.status_warning_fg)
                    .wrap(),
            );
        }
        root = root.child(
            col()
                .key(format!("{key}/diagnostics"))
                .w_full()
                .min_w(0.0)
                .gap(4.0)
                .pad_xy(10.0, 8.0)
                .radius(6.0)
                .bg(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(
                    row()
                        .items(Align::Center)
                        .gap(6.0)
                        .child(icons::render(&icons::raw::TRIANGLE_ALERT, 13.0, t.status_warning_fg))
                        .child(
                            text("App binding diagnostics")
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.status_warning_fg),
                        ),
                )
                .child(diag_col),
        );
    }

    // Render error banner.
    if let Some(err) = &snapshot.render_error {
        root = root.child(
            row()
                .key(format!("{key}/render-err"))
                .w_full()
                .min_w(0.0)
                .items(Align::Start)
                .gap(6.0)
                .pad_xy(10.0, 8.0)
                .radius(6.0)
                .bg(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(icons::render(&icons::raw::TRIANGLE_ALERT, 13.0, t.status_danger_fg))
                .child(
                    text(err.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    // Main OpenUI visual body (Run mode) or empty-root notice.
    if source.trim().is_empty() {
        if has_committed_doc {
            root = root.child(
                el()
                    .key(format!("{key}/empty-root"))
                    .w_full()
                    .pad(12.0)
                    .radius(6.0)
                    .bg(t.bg_layer_2.alpha(0.35))
                    .border(1.0, t.border_subtle)
                    .child(
                        text("App rendered an empty root.")
                            .font(text_xs(weight::NORMAL))
                            .color(t.muted_foreground),
                    ),
            );
        }
    } else {
        root = root.child(openui::view_openui_fence(
            s,
            cx,
            &format!("{key}/run-g{}", snapshot.generation),
            &source,
            false,
            session_id.unwrap_or(""),
        ));
    }

    // Per-statement Strip: every mutation (with risk badge + last status) and every non-healthy
    // query (Load / Refresh / Retry buttons).
    if !bindings.is_empty() {
        root = root.child(view_statement_strip(
            cx,
            key,
            record_call_id,
            &snapshot,
            &bindings,
            offline,
            &rev_key,
        ));
    }

    // Collapsible `Source` disclosure at the bottom (matching AppHost.tsx).
    if !source.trim().is_empty() {
        root = root.child(view_source_disclosure(s, cx, key, &source));
    }

    root
}

fn view_statement_strip(
    cx: &Cx<State>,
    key: &str,
    record_call_id: &str,
    snapshot: &AppHostEntry,
    bindings: &[AppBinding],
    offline: bool,
    rev_key: &str,
) -> El {
    let t = tok(cx);
    let mut strip = col()
        .key(format!("{key}/strip"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .pad_top(4.0);

    for b in bindings {
        let is_mutation = b.kind == "mutation";
        let in_flight = snapshot.running_stmts.contains_key(&b.statement_id);
        let result = snapshot.call_results.get(&b.statement_id);
        let status = if in_flight {
            Some(CallStatus::Running)
        } else {
            result.map(|r| r.status)
        };

        // Always show mutations; show queries when non-healthy or not yet succeeded.
        if !is_mutation && status == Some(CallStatus::Succeeded) {
            continue;
        }

        let (risk_label, risk_bg, risk_fg) = match b.risk {
            Risk::ReadOnly => ("read_only", t.status_info_bg, t.status_info_fg),
            Risk::Mutating => ("mutating", t.status_warning_bg, t.status_warning_fg),
            Risk::Destructive => ("destructive", t.status_danger_bg, t.status_danger_fg),
        };

        let status_label = match status {
            Some(CallStatus::Running) => "running",
            Some(CallStatus::Succeeded) => "succeeded",
            Some(CallStatus::Failed) => "failed",
            Some(CallStatus::Unknown) => "unknown",
            Some(CallStatus::NeedsApproval) => "needs approval",
            Some(CallStatus::Unavailable) => "unavailable",
            Some(CallStatus::Busy) => "busy",
            Some(CallStatus::Cancelled) => "cancelled",
            None => {
                if is_mutation {
                    "ready"
                } else {
                    "idle"
                }
            }
        };

        let action_label = match (is_mutation, status) {
            (true, _) => "Run",
            (false, None | Some(CallStatus::NeedsApproval)) => "Load",
            (false, Some(CallStatus::Failed | CallStatus::Busy | CallStatus::Unknown)) => "Retry",
            (false, _) => "Refresh",
        };

        let disabled = offline || in_flight || status == Some(CallStatus::Unavailable);
        let k_call = key.to_owned();
        let rc_call = record_call_id.to_owned();
        let stmt_call = b.statement_id.clone();
        let inst_call = snapshot.instance_id.clone();
        let gen_call = snapshot.generation;
        let rk_call = rev_key.to_owned();
        let trigger = if is_mutation {
            Trigger::Press
        } else if status.is_none() {
            Trigger::Load
        } else {
            Trigger::Refresh
        };

        let mut line = row()
            .key(format!("{key}/stmt/{}", b.statement_id))
            .w_full()
            .min_w(0.0)
            .items(Align::Center)
            .gap(6.0)
            .pad_xy(8.0, 5.0)
            .radius(6.0)
            .bg(t.bg_layer_2.alpha(0.45))
            .border(1.0, t.border_subtle)
            .child(
                text(format!("{} ({})", b.tool, b.statement_id))
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                el()
                    .pad_xy(5.0, 1.5)
                    .radius(4.0)
                    .bg(risk_bg)
                    .child(
                        text(risk_label)
                            .font(text_px(10.0, 13.0, weight::MEDIUM))
                            .color(risk_fg),
                    ),
            )
            .child(
                text(status_label)
                    .font(text_xs(weight::NORMAL))
                    .color(t.muted_foreground),
            )
            .child(
                button_with(
                    cx,
                    action_label,
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("{key}/stmt-btn/{}", b.statement_id))
                        .disabled(disabled),
                )
                .on_press(move |st: &mut State, _tx| {
                    invoke_app_tool(
                        st,
                        &k_call,
                        &rc_call,
                        &inst_call,
                        gen_call,
                        &stmt_call,
                        trigger,
                        Value::Object(Map::new()),
                        &rk_call,
                    );
                }),
            );

        if let Some(res) = result
            && res.is_error
            && !res.content.trim().is_empty()
        {
            line = col()
                .key(format!("{key}/stmt-wrap/{}", b.statement_id))
                .w_full()
                .min_w(0.0)
                .gap(3.0)
                .child(line)
                .child(
                    text(res.content.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                );
        }

        strip = strip.child(line);
    }

    strip
}

/// Hydrate an `AppDoc` via `methods::GetApp` and seed `recent_calls` into the local host entry.
pub fn load_app_doc(
    s: &mut State,
    host_key: &str,
    record_call_id: &str,
    session_id: Option<&str>,
    rev_key: &str,
) {
    APP_HOSTS.with(|map| {
        let mut m = map.borrow_mut();
        let entry = m
            .entry(host_key.to_owned())
            .or_insert_with(|| AppHostEntry::new(host_key));
        entry.loading = true;
        entry.load_error = None;
    });
    bump_rev(s, rev_key);

    let hk = host_key.to_owned();
    let rk = rev_key.to_owned();
    s.rpc.call::<methods::GetApp>(
        (record_call_id.to_owned(), session_id.map(str::to_owned)),
        move |st, res, _tx| {
            APP_HOSTS.with(|map| {
                let mut m = map.borrow_mut();
                let entry = m
                    .entry(hk.clone())
                    .or_insert_with(|| AppHostEntry::new(&hk));
                entry.loading = false;
                match res {
                    Ok(doc) => {
                        entry.generation = entry.generation.wrapping_add(1);
                        entry.call_results.clear();
                        for call in &doc.recent_calls {
                            entry
                                .call_results
                                .entry(call.statement_id.clone())
                                .or_insert_with(|| AppToolResult {
                                    content: call.content.clone(),
                                    is_error: call.is_error,
                                    request_id: call.request_id.clone(),
                                    status: call.status,
                                    structured: call.structured.clone(),
                                });
                        }
                        entry.doc = Some(doc);
                        entry.load_error = None;
                    }
                    Err(err) => {
                        entry.load_error = Some(err.to_string());
                    }
                }
            });
            bump_rev(st, &rk);
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn invoke_app_tool(
    s: &mut State,
    host_key: &str,
    record_call_id: &str,
    instance_id: &str,
    generation: u64,
    statement_id: &str,
    trigger: Trigger,
    args: Value,
    rev_key: &str,
) {
    let request_id = next_req_id(statement_id);
    let action_id = if trigger == Trigger::Press {
        Some(format!("press_{request_id}"))
    } else {
        None
    };

    APP_HOSTS.with(|map| {
        let mut m = map.borrow_mut();
        if let Some(entry) = m.get_mut(host_key) {
            entry
                .running_stmts
                .insert(statement_id.to_owned(), request_id.clone());
        }
    });
    bump_rev(s, rev_key);

    let call_args = CallArgs {
        action_id,
        args,
        generation,
        instance_id: instance_id.to_owned(),
        record_call_id: record_call_id.to_owned(),
        request_id: request_id.clone(),
        statement_id: statement_id.to_owned(),
        trigger,
    };

    let hk = host_key.to_owned();
    let stmt = statement_id.to_owned();
    let rk = rev_key.to_owned();
    s.rpc
        .call::<methods::AppCallTool>((call_args,), move |st, res, _tx| {
            APP_HOSTS.with(|map| {
                let mut m = map.borrow_mut();
                if let Some(entry) = m.get_mut(&hk) {
                    entry.running_stmts.remove(&stmt);
                    match res {
                        Ok(result) => {
                            entry.call_results.insert(stmt.clone(), result);
                        }
                        Err(err) => {
                            entry.call_results.insert(
                                stmt.clone(),
                                AppToolResult {
                                    content: err.to_string(),
                                    is_error: true,
                                    request_id: request_id.clone(),
                                    status: CallStatus::Failed,
                                    structured: Value::Null,
                                },
                            );
                        }
                    }
                }
            });
            bump_rev(st, &rk);
        });
}

/// Release server-side resources when an `AppHost` view unmounts (`methods::AppClose`).
pub fn close_app_host(s: &mut State, host_key: &str) {
    let instance_id = APP_HOSTS.with(|map| map.borrow_mut().remove(host_key).map(|e| e.instance_id));
    if let Some(id) = instance_id {
        s.rpc.call::<methods::AppClose>((id,), |_, _, _| {});
    }
}

fn view_loading_skeleton(cx: &Cx<State>, key: &str) -> El {
    let t = tok(cx);
    col()
        .key(format!("{key}/loading"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .pad(12.0)
        .radius(8.0)
        .bg(t.bg_layer_2.alpha(0.35))
        .border(1.0, t.border_subtle)
        .child(
            row()
                .items(Align::Center)
                .gap(6.0)
                .child(icons::render(&icons::raw::LOADER_CIRCLE, 13.0, t.muted_foreground))
                .child(
                    text("Loading app…")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.muted_foreground),
                ),
        )
        .child(el().w_full().h(18.0).radius(4.0).bg(t.muted.alpha(0.35)))
        .child(el().w_full().h(48.0).radius(4.0).bg(t.muted.alpha(0.25)))
}

fn view_preview_mode(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    draft_source: &str,
    applying_patch: bool,
    merge_error: Option<&str>,
    session_id: &str,
) -> El {
    let t = tok(cx);
    let badge_text = if applying_patch {
        "Applying patch…"
    } else {
        "Streaming app preview…"
    };

    let mut box_el = col()
        .key(format!("{key}/preview"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(
            row()
                .items(Align::Center)
                .gap(6.0)
                .child(icons::render(&icons::raw::LOADER_CIRCLE, 12.0, t.fg_accent))
                .child(
                    text(badge_text)
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_accent),
                ),
        );

    if let Some(err) = merge_error {
        box_el = box_el.child(
            row()
                .w_full()
                .min_w(0.0)
                .items(Align::Center)
                .gap(6.0)
                .pad_xy(8.0, 6.0)
                .radius(6.0)
                .bg(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(icons::render(&icons::raw::TRIANGLE_ALERT, 13.0, t.status_danger_fg))
                .child(
                    text(err)
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    if !draft_source.trim().is_empty() {
        box_el = box_el.child(openui::view_openui_fence(
            s,
            cx,
            &format!("{key}/preview-fence"),
            draft_source,
            true,
            session_id,
        ));
    }

    box_el
}

fn view_error_with_retry(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    record_call_id: &str,
    session_id: Option<&str>,
    error: &str,
    source: &str,
) -> El {
    let t = tok(cx);
    let k_retry = key.to_owned();
    let rc_retry = record_call_id.to_owned();
    let sess_retry = session_id.map(str::to_owned);
    let rk_retry = format!("app-host:rev:{key}");

    let mut box_el = col()
        .key(format!("{key}/load-err"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .pad(10.0)
        .radius(6.0)
        .bg(t.status_danger_bg)
        .border(1.0, t.status_danger_border)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items(Align::Center)
                .gap(6.0)
                .child(icons::render(&icons::raw::TRIANGLE_ALERT, 14.0, t.status_danger_fg))
                .child(
                    text("Could not load interactive app")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.status_danger_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    button_with(
                        cx,
                        "Retry",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("{key}/retry-load")),
                    )
                    .on_press(move |st: &mut State, _tx| {
                        load_app_doc(st, &k_retry, &rc_retry, sess_retry.as_deref(), &rk_retry);
                    }),
                ),
        )
        .child(
            text(error)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );

    if !source.trim().is_empty() {
        box_el = box_el.child(view_source_disclosure(s, cx, key, source));
    }

    box_el
}

fn view_source_fallback(
    s: &State,
    cx: &Cx<State>,
    key: &str,
    reason: &str,
    source: &str,
) -> El {
    let t = tok(cx);
    let mut box_el = col()
        .key(format!("{key}/source-fallback"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .pad(10.0)
        .radius(6.0)
        .bg(t.bg_layer_2.alpha(0.45))
        .border(1.0, t.border_subtle)
        .child(
            row()
                .items(Align::Center)
                .gap(6.0)
                .child(icons::render(&icons::raw::INFO, 13.0, t.muted_foreground))
                .child(
                    text(reason)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    if !source.trim().is_empty() {
        box_el = box_el.child(view_source_disclosure(s, cx, key, source));
    }
    box_el
}

fn view_source_disclosure(s: &State, cx: &Cx<State>, key: &str, source: &str) -> El {
    let t = tok(cx);
    let open_key = format!("{key}/source-open");
    let open = s.ui.is_open(&open_key);
    let tk = open_key.clone();

    let mut box_el = col().w_full().min_w(0.0).gap(4.0).child(
        row()
            .key(format!("{key}/source-toggle"))
            .items(Align::Center)
            .gap(4.0)
            .pad_xy(4.0, 2.0)
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .bg_hover(t.accent.alpha(0.4))
            .press_on_return()
            .on_press(move |st: &mut State, _tx| {
                st.ui.toggle(&tk);
            })
            .child(icons::render(
                if open {
                    &icons::raw::CHEVRON_DOWN
                } else {
                    &icons::raw::CHEVRON_RIGHT
                },
                12.0,
                t.muted_foreground,
            ))
            .child(
                text("Source")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.muted_foreground),
            ),
    );

    if open {
        box_el = box_el.child(
            el()
                .key(format!("{key}/source-code"))
                .w_full()
                .min_w(0.0)
                .pad(8.0)
                .radius(6.0)
                .bg(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(
                    text(source)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                ),
        );
    }

    box_el
}
