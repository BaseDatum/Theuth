//! Batched secret access approval card (`BatchApprovalCard`): seal timer countdown,
//! interactive per-secret toggle chips, per-call breakdown table, `allow_session_remember`
//! checkbox, and `ResolveApprovalBatch` submission.
//!
//! Lane: `session-approvals`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/BatchApprovalCard.tsx`
//! - `crates/desktop/ui/src/store/secret-batch-core.ts`

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, text};
use serde_json::Value;

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::session::{CardCtx, PendingApproval};
use crate::theme::{Tok, radius, sp, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::methods;
use crate::wire::types::{ApprovalBatchDecision, SessionSecretAllow, TasksDecision};

/// One secret referenced by a batched approval call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretRefInfo {
    pub id: String,
    pub label: String,
    pub source_kind: String,
}

/// Normalized member of a secret approval batch.
#[derive(Clone, Debug)]
pub struct BatchMember {
    pub approval_id: String,
    pub session_id: String,
    pub root_session: String,
    pub tool: String,
    pub summary: String,
    pub detail: Value,
    pub secret_refs: Vec<SecretRefInfo>,
    pub expires_ms: Option<u64>,
    pub sealed: bool,
    pub collecting_until_ms: Option<u64>,
    pub allow_session_remember: bool,
    pub double_mode: Option<String>,
}

/// Aggregated secret chip shown in the batch header (`computeChips` in `secret-batch-core.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChipState {
    pub id: String,
    pub label: String,
    pub source_kind: String,
    pub count: usize,
    pub excluded: bool,
}

/// Per-call resolution preview (`computeCallStates` in `secret-batch-core.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallState {
    pub approval_id: String,
    pub tool: String,
    pub summary: String,
    pub will_run: bool,
    pub secret_labels: Vec<(String, bool)>,
}

/// Ephemeral UI state per `batch_id` (excluded secret IDs, session-remember checkbox, busy/error).
#[derive(Clone, Debug, Default)]
struct BatchUiState {
    excluded: BTreeSet<String>,
    remember: bool,
    busy: bool,
    error: Option<String>,
    resolved_note: Option<String>,
}

thread_local! {
    static BATCH_UI: RefCell<BTreeMap<String, BatchUiState>> = const { RefCell::new(BTreeMap::new()) };
}

fn read_batch_ui(batch_id: &str) -> BatchUiState {
    BATCH_UI.with(|m| m.borrow().get(batch_id).cloned().unwrap_or_default())
}

fn update_batch_ui(batch_id: &str, f: impl FnOnce(&mut BatchUiState)) {
    BATCH_UI.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(batch_id.to_owned()).or_default();
        f(entry);
    });
}

/// Compact one-line summary for a call inside a secret batch (`shortCallSummary`).
pub fn short_call_summary(tool: &str, summary: &str, detail: &Value) -> String {
    if !summary.trim().is_empty() {
        return summary.trim().to_owned();
    }
    if let Some(cmd) = detail
        .get("command")
        .or_else(|| detail.get("args").and_then(|a| a.get("command")))
        .and_then(Value::as_str)
    {
        let trimmed = cmd.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    if let Some(url) = detail
        .get("url")
        .or_else(|| detail.get("args").and_then(|a| a.get("url")))
        .and_then(Value::as_str)
    {
        return format!("{tool} {url}");
    }
    tool.to_owned()
}

/// Compute ordered deduplicated secret chips from batch members (`computeChips`).
pub fn compute_chips(members: &[BatchMember], excluded: &BTreeSet<String>) -> Vec<ChipState> {
    let mut order: Vec<String> = Vec::new();
    let mut counts: BTreeMap<String, (String, String, usize)> = BTreeMap::new();

    for m in members {
        let mut seen_in_call: BTreeSet<&str> = BTreeSet::new();
        for r in &m.secret_refs {
            if !seen_in_call.insert(r.id.as_str()) {
                continue;
            }
            if let Some(entry) = counts.get_mut(&r.id) {
                entry.2 += 1;
            } else {
                order.push(r.id.clone());
                counts.insert(
                    r.id.clone(),
                    (r.label.clone(), r.source_kind.clone(), 1),
                );
            }
        }
    }

    order
        .into_iter()
        .filter_map(|id| {
            let (label, source_kind, count) = counts.remove(&id)?;
            let is_excl = excluded.contains(&id);
            Some(ChipState {
                id,
                label,
                source_kind,
                count,
                excluded: is_excl,
            })
        })
        .collect()
}

/// Compute per-call allow/deny preview given currently excluded secrets (`computeCallStates`).
pub fn compute_call_states(members: &[BatchMember], excluded: &BTreeSet<String>) -> Vec<CallState> {
    members
        .iter()
        .map(|m| {
            let any_excluded = m.secret_refs.iter().any(|r| excluded.contains(&r.id));
            let secret_labels = m
                .secret_refs
                .iter()
                .map(|r| (r.label.clone(), excluded.contains(&r.id)))
                .collect();
            CallState {
                approval_id: m.approval_id.clone(),
                tool: m.tool.clone(),
                summary: short_call_summary(&m.tool, &m.summary, &m.detail),
                will_run: !any_excluded,
                secret_labels,
            }
        })
        .collect()
}

/// Build `ResolveApprovalBatch` decisions for the current exclusion mask (`buildBatchDecisions`).
pub fn build_batch_decisions(
    members: &[BatchMember],
    excluded: &BTreeSet<String>,
) -> Vec<ApprovalBatchDecision> {
    members
        .iter()
        .map(|m| {
            let any_excluded = m.secret_refs.iter().any(|r| excluded.contains(&r.id));
            if any_excluded {
                ApprovalBatchDecision {
                    id: m.approval_id.clone(),
                    decision: TasksDecision::Deny,
                    reason: Some("excluded by owner".to_owned()),
                }
            } else {
                ApprovalBatchDecision {
                    id: m.approval_id.clone(),
                    decision: TasksDecision::Allow,
                    reason: None,
                }
            }
        })
        .collect()
}

fn source_dot_color(t: &Tok, source_kind: &str) -> Color {
    match source_kind.to_ascii_lowercase().as_str() {
        "vault" | "local" => t.project_plum,
        "bw" | "bitwarden" => t.project_lapis,
        "aws" | "aws_secretsmanager" => t.share_amber,
        "1p" | "onepassword" => t.project_faience,
        _ => t.fg_secondary,
    }
}

fn extract_secret_refs(approval: &PendingApproval) -> Vec<SecretRefInfo> {
    let mut out = Vec::new();
    let refs_val = approval
        .detail
        .get("secret_refs")
        .or_else(|| approval.detail.get("secrets"))
        .or_else(|| {
            approval
                .detail
                .get("secret_batch")
                .and_then(|b| b.get("secret_refs"))
        });

    if let Some(arr) = refs_val.and_then(Value::as_array) {
        for item in arr {
            if let Some(obj) = item.as_object() {
                let id = obj
                    .get("id")
                    .or_else(|| obj.get("secret_id"))
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if id.is_empty() {
                    continue;
                }
                let label = obj
                    .get("label")
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_owned();
                let source_kind = obj
                    .get("source_kind")
                    .or_else(|| obj.get("source"))
                    .or_else(|| obj.get("backend"))
                    .and_then(Value::as_str)
                    .unwrap_or("vault")
                    .to_owned();
                out.push(SecretRefInfo {
                    id,
                    label,
                    source_kind,
                });
            } else if let Some(s) = item.as_str() {
                out.push(SecretRefInfo {
                    id: s.to_owned(),
                    label: s.to_owned(),
                    source_kind: "vault".to_owned(),
                });
            }
        }
    }

    if out.is_empty() {
        if let Some(name) = approval
            .detail
            .get("secret_name")
            .or_else(|| approval.detail.get("name"))
            .and_then(Value::as_str)
        {
            out.push(SecretRefInfo {
                id: name.to_owned(),
                label: name.to_owned(),
                source_kind: approval
                    .detail
                    .get("source_kind")
                    .and_then(Value::as_str)
                    .unwrap_or("vault")
                    .to_owned(),
            });
        }
    }
    out
}

fn collect_members(s: &State, ctx_session_id: &str, batch_id: &str) -> Vec<BatchMember> {
    let mut members: Vec<BatchMember> = s
        .session
        .approvals
        .values()
        .filter(|a| {
            a.group_id.as_deref() == Some(batch_id)
                || a.detail.get("batch_id").and_then(Value::as_str) == Some(batch_id)
                || a.detail
                    .get("secret_batch")
                    .and_then(|b| b.get("batch_id"))
                    .and_then(Value::as_str)
                    == Some(batch_id)
        })
        .map(|a| {
            let sealed = a
                .detail
                .get("sealed")
                .or_else(|| {
                    a.detail
                        .get("secret_batch")
                        .and_then(|b| b.get("sealed"))
                })
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let collecting_until_ms = a
                .detail
                .get("collecting_until_ms")
                .or_else(|| a.detail.get("seal_at_ms"))
                .or_else(|| {
                    a.detail
                        .get("secret_batch")
                        .and_then(|b| b.get("collecting_until_ms"))
                })
                .and_then(Value::as_u64);
            let allow_session_remember = a
                .detail
                .get("allow_session_remember")
                .or_else(|| {
                    a.detail
                        .get("secret_batch")
                        .and_then(|b| b.get("allow_session_remember"))
                })
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let root_session = a
                .detail
                .get("root_session")
                .and_then(Value::as_str)
                .unwrap_or(ctx_session_id)
                .to_owned();
            let double_mode = a
                .detail
                .get("double_confirm")
                .or_else(|| a.detail.get("double"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            BatchMember {
                approval_id: a.id.clone(),
                session_id: a.session_id.clone(),
                root_session,
                tool: a.tool.clone(),
                summary: a.summary.clone(),
                detail: a.detail.clone(),
                secret_refs: extract_secret_refs(a),
                expires_ms: a.expires_ms,
                sealed,
                collecting_until_ms,
                allow_session_remember,
                double_mode,
            }
        })
        .collect();

    // Fallback: synthesize from `s.session.secrets` if approvals store parked batch entries there.
    if members.is_empty() {
        for sec in s.session.secrets.values() {
            if sec.batch_id.as_deref() == Some(batch_id) {
                members.push(BatchMember {
                    approval_id: sec.id.clone(),
                    session_id: sec.session_id.clone(),
                    root_session: ctx_session_id.to_owned(),
                    tool: "secret_read".to_owned(),
                    summary: if sec.reason.is_empty() {
                        format!("Read secret {}", sec.name)
                    } else {
                        sec.reason.clone()
                    },
                    detail: Value::Null,
                    secret_refs: vec![SecretRefInfo {
                        id: sec.name.clone(),
                        label: sec.name.clone(),
                        source_kind: "vault".to_owned(),
                    }],
                    expires_ms: sec.expires_ms,
                    sealed: true,
                    collecting_until_ms: None,
                    allow_session_remember: true,
                    double_mode: Some("none".to_owned()),
                });
            }
        }
    }

    members.sort_by(|a, b| a.approval_id.cmp(&b.approval_id));
    members
}

fn format_remaining_secs(until_ms: u64, now: u64) -> String {
    let rem_ms = until_ms.saturating_sub(now);
    let secs = rem_ms.div_ceil(1000);
    if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

fn submit_batch(
    s: &mut State,
    tx: &mut Tx,
    batch_id: String,
    decisions: Vec<ApprovalBatchDecision>,
    session_allow: Option<SessionSecretAllow>,
    resolved_label: String,
) {
    update_batch_ui(&batch_id, |u| {
        u.busy = true;
        u.error = None;
    });
    tx.instant();

    let bid = batch_id.clone();
    let ids: Vec<String> = decisions.iter().map(|d| d.id.clone()).collect();
    s.rpc.call::<methods::ResolveApprovalBatch>(
        (decisions, session_allow),
        move |s, res, tx| {
            match res {
                Ok(_) => {
                    for id in &ids {
                        s.session.approvals.remove(id);
                        s.session.secrets.remove(id);
                    }
                    update_batch_ui(&bid, |u| {
                        u.busy = false;
                        u.error = None;
                        u.resolved_note = Some(resolved_label);
                    });
                }
                Err(err) => {
                    update_batch_ui(&bid, |u| {
                        u.busy = false;
                        u.error = Some(err.message);
                    });
                }
            }
            tx.instant();
        },
    );
}

/// Frozen seam: render a `BatchApprovalCard` for `batch_id`.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, batch_id: &str) -> El {
    let t = tok(cx);
    let ui = read_batch_ui(batch_id);
    let members = collect_members(s, ctx.session_id, batch_id);
    let card_key = format!("batch-approval:{batch_id}");

    if members.is_empty() {
        let note = ui
            .resolved_note
            .unwrap_or_else(|| "Secret access batch resolved.".to_owned());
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
            .child(icons::check_circle_2(14.0, t.status_success_fg).shrink_by(0.0))
            .child(
                text(note)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .min_w(0.0)
                    .grow(1.0)
                    .wrap(),
            );
    }

    let now = now_ms();
    let collecting_until = members.iter().filter_map(|m| m.collecting_until_ms).max();
    let is_collecting = members.iter().any(|m| !m.sealed)
        || collecting_until.is_some_and(|until| until > now);
    let earliest_expiry = members.iter().filter_map(|m| m.expires_ms).min();
    let allow_remember = members.iter().any(|m| m.allow_session_remember);
    let root_session = members
        .first()
        .map(|m| m.root_session.clone())
        .unwrap_or_else(|| ctx.session_id.to_owned());
    let double_mode = members
        .first()
        .and_then(|m| m.double_mode.as_deref())
        .unwrap_or("none");

    let chips = compute_chips(&members, &ui.excluded);
    let call_states = compute_call_states(&members, &ui.excluded);
    let total_calls = call_states.len();
    let will_run_count = call_states.iter().filter(|c| c.will_run).count();
    let excluded_count = ui.excluded.len();
    let disabled = ctx.read_only || ui.busy || is_collecting;

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.status_warning_border.alpha(0.55))
        .clip_rounded(radius::MD);

    // 1. Collecting / seal-timer countdown banner.
    if is_collecting {
        let rem = collecting_until
            .map(|u| format!(" ({})", format_remaining_secs(u, now)))
            .unwrap_or_default();
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(sp(3.0))
                .py(6.0)
                .fill(t.status_warning_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.status_warning_border.alpha(0.3))
                .child(icons::clock(13.0, t.status_warning_fg).shrink_by(0.0))
                .child(
                    text(format!("Collecting related secret reads…{rem}"))
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.status_warning_fg)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    // 2. Header row: Lock icon + title + scope subtitle + expiry/double pill.
    let title_str = if total_calls == 1 {
        "Allow 1 secret read?".to_owned()
    } else {
        format!("Allow {total_calls} secret reads?")
    };
    let subtitle_str = format!(
        "{total_calls} call{} · {} unique secret{}",
        if total_calls == 1 { "" } else { "s" },
        chips.len(),
        if chips.len() == 1 { "" } else { "s" },
    );

    let mut meta_row = row().items_center().gap(6.0).shrink_by(0.0);
    if let Some(exp) = earliest_expiry {
        if exp > now {
            meta_row = meta_row.child(
                row()
                    .items_center()
                    .gap(3.0)
                    .px(6.0)
                    .py(2.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_2)
                    .child(icons::clock(11.0, t.fg_tertiary))
                    .child(
                        text(format_remaining_secs(exp, now))
                            .font(text_px(10.5, 14.0, weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
            );
        }
    }
    meta_row = meta_row.child(
        el()
            .px(6.0)
            .py(2.0)
            .radius(radius::FULL)
            .fill(t.bg_layer_2)
            .border(1.0, t.border_subtle)
            .child(
                text(format!("double: {double_mode}"))
                    .font(text_px(10.5, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
    );

    let header = row()
        .w_full()
        .min_w(0.0)
        .items_start()
        .justify_between()
        .gap(8.0)
        .px(sp(3.5))
        .py(sp(3.0))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_start()
                .gap(8.0)
                .min_w(0.0)
                .grow(1.0)
                .child(el().pt(2.0).shrink_by(0.0).child(icons::lock(15.0, t.status_warning_fg)))
                .child(
                    col()
                        .min_w(0.0)
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            text(title_str)
                                .font(text_px(13.0, 18.0, weight::SEMIBOLD))
                                .color(t.fg_primary)
                                .w_full()
                                .wrap(),
                        )
                        .child(
                            text(subtitle_str)
                                .font(text_px(11.5, 16.0, weight::NORMAL))
                                .color(t.fg_secondary)
                                .w_full()
                                .wrap(),
                        ),
                ),
        )
        .child(meta_row);

    card = card.child(header);

    // 3. Interactive secret toggle chips.
    let mut chips_wrap = row().w_full().min_w(0.0).gap(6.0).flex_wrap();
    for chip in &chips {
        let dot_color = source_dot_color(t, &chip.source_kind);
        let bid = batch_id.to_owned();
        let chip_id = chip.id.clone();
        let chip_key = format!("{card_key}/chip/{}", chip.id);
        let is_excl = chip.excluded;

        let mut label_el = text(chip.label.clone())
            .font(text_xs_mono(weight::MEDIUM))
            .color(if is_excl { t.fg_tertiary } else { t.fg_primary });
        if is_excl {
            label_el = label_el.strike(0, chip.label.len(), Some(t.fg_tertiary));
        }

        let mut chip_btn = row()
            .key(chip_key)
            .items_center()
            .gap(5.0)
            .px(8.0)
            .py(4.0)
            .radius(radius::FULL)
            .fill(if is_excl {
                t.bg_layer_2.alpha(0.45)
            } else {
                t.bg_layer_2
            })
            .border(
                1.0,
                if is_excl {
                    t.border_subtle
                } else {
                    t.border_default
                },
            )
            .opacity(if is_excl { 0.60 } else { 1.0 })
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .focusable(!disabled)
            .press_on_return()
            .label(format!(
                "{} secret {}",
                if is_excl { "Include" } else { "Exclude" },
                chip.label
            ))
            .child(
                el().size(7.0, 7.0)
                    .radius(radius::FULL)
                    .fill(dot_color)
                    .shrink_by(0.0),
            )
            .child(if is_excl {
                icons::minus(11.0, t.fg_tertiary).shrink_by(0.0)
            } else {
                icons::check(11.0, t.status_success_fg).shrink_by(0.0)
            })
            .child(label_el);

        if chip.count > 1 {
            chip_btn = chip_btn.child(
                text(format!("×{}", chip.count))
                    .font(text_px(10.5, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }

        if !disabled {
            chip_btn = chip_btn.on_press(move |_s: &mut State, tx: &mut Tx| {
                update_batch_ui(&bid, |u| {
                    if !u.excluded.remove(&chip_id) {
                        u.excluded.insert(chip_id.clone());
                    }
                });
                tx.instant();
            });
        }

        chips_wrap = chips_wrap.child(chip_btn);
    }

    let chips_section = col()
        .w_full()
        .min_w(0.0)
        .px(sp(3.5))
        .py(sp(2.5))
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            text("Click a secret to exclude calls that need it:")
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(chips_wrap);

    card = card.child(chips_section);

    // 4. Per-call breakdown list.
    let mut calls_col = col()
        .w_full()
        .min_w(0.0)
        .px(sp(3.5))
        .py(sp(2.0))
        .gap(6.0);

    for (idx, call) in call_states.iter().enumerate() {
        let status_pill = el()
            .px(6.0)
            .py(1.5)
            .radius(radius::FULL)
            .fill(if call.will_run {
                t.status_success_bg
            } else {
                t.status_danger_bg
            })
            .shrink_by(0.0)
            .child(
                text(if call.will_run {
                    "will run"
                } else {
                    "will be denied"
                })
                .font(text_px(10.5, 14.0, weight::MEDIUM))
                .color(if call.will_run {
                    t.status_success_fg
                } else {
                    t.status_danger_fg
                }),
            );

        let mut summary_el = text(call.summary.clone())
            .font(text_xs_mono(weight::NORMAL))
            .color(if call.will_run {
                t.fg_primary
            } else {
                t.fg_tertiary
            })
            .w_full()
            .wrap();
        if !call.will_run {
            summary_el = summary_el.strike(0, call.summary.len(), Some(t.fg_tertiary));
        }

        let mut refs_row = row().gap(4.0).flex_wrap().min_w(0.0);
        for (lbl, excl) in &call.secret_labels {
            refs_row = refs_row.child(
                el()
                    .px(5.0)
                    .py(1.0)
                    .radius(4.0)
                    .fill(if *excl {
                        t.status_danger_bg
                    } else {
                        t.bg_layer_2
                    })
                    .child(
                        text(lbl.clone())
                            .font(text_px(10.0, 13.0, weight::NORMAL))
                            .color(if *excl {
                                t.status_danger_fg
                            } else {
                                t.fg_secondary
                            }),
                    ),
            );
        }

        calls_col = calls_col.child(
            row()
                .key(format!("{card_key}/call/{idx}/{}", call.approval_id))
                .w_full()
                .min_w(0.0)
                .items_start()
                .justify_between()
                .gap(8.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.bg_page.alpha(0.55))
                .border(1.0, t.border_subtle)
                .child(
                    col()
                        .min_w(0.0)
                        .grow(1.0)
                        .gap(4.0)
                        .child(summary_el)
                        .child(refs_row),
                )
                .child(status_pill),
        );
    }

    card = card.child(calls_col);

    // 5. Session remember checkbox.
    if allow_remember {
        let bid = batch_id.to_owned();
        let checked = ui.remember;
        let checkbox_box = el()
            .size(15.0, 15.0)
            .radius(4.0)
            .fill(if checked { t.primary } else { t.bg_page })
            .border(
                1.0,
                if checked {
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

        let mut check_row = row()
            .key(format!("{card_key}/remember"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(sp(3.5))
            .py(sp(2.0))
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .focusable(!disabled)
            .press_on_return()
            .label("Don't ask again for these secrets this session")
            .child(checkbox_box)
            .child(
                text("Don't ask again for these secrets this session")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .min_w(0.0)
                    .grow(1.0)
                    .wrap(),
            );

        if !disabled {
            check_row = check_row.on_press(move |_s: &mut State, tx: &mut Tx| {
                update_batch_ui(&bid, |u| u.remember = !u.remember);
                tx.instant();
            });
        }
        card = card.child(check_row);
    }

    // Error banner if RPC failed.
    if let Some(ref err_msg) = ui.error {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(sp(3.5))
                .py(6.0)
                .fill(t.status_danger_bg)
                .child(icons::alert_circle(13.0, t.status_danger_fg).shrink_by(0.0))
                .child(
                    text(err_msg.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    // 6. Footer: summary + Deny all / Approve selected / Approve all buttons.
    let summary_text = if will_run_count == 0 {
        format!("All {total_calls} calls will be denied")
    } else if will_run_count == total_calls {
        format!("All {total_calls} calls will run")
    } else {
        format!("{will_run_count} of {total_calls} calls will run")
    };

    // Deny all button
    let bid_deny = batch_id.to_owned();
    let members_deny = members.clone();
    let deny_all_btn = button_with(
        cx,
        "Deny all",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("{card_key}/deny-all"))
            .disabled(disabled),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        let decisions: Vec<ApprovalBatchDecision> = members_deny
            .iter()
            .map(|m| ApprovalBatchDecision {
                id: m.approval_id.clone(),
                decision: TasksDecision::Deny,
                reason: Some("denied by owner".to_owned()),
            })
            .collect();
        submit_batch(
            s,
            tx,
            bid_deny.clone(),
            decisions,
            None,
            format!("Denied all {} secret reads.", members_deny.len()),
        );
    });

    // Primary submit button: "Approve all N" or "Approve selected (K)"
    let approve_label = if excluded_count > 0 && will_run_count > 0 {
        format!("Approve selected ({will_run_count})")
    } else {
        format!("Approve all {total_calls}")
    };
    let bid_allow = batch_id.to_owned();
    let members_allow = members.clone();
    let excluded_allow = ui.excluded.clone();
    let remember_allow = ui.remember && allow_remember;
    let root_allow = root_session.clone();
    let kept_secret_ids: Vec<String> = chips
        .iter()
        .filter(|c| !c.excluded)
        .map(|c| c.id.clone())
        .collect();
    let approve_disabled = disabled || will_run_count == 0;

    let approve_btn = button_with(
        cx,
        approve_label,
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key(format!("{card_key}/approve"))
            .disabled(approve_disabled)
            .default_button(!approve_disabled),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        let decisions = build_batch_decisions(&members_allow, &excluded_allow);
        let session_allow = if remember_allow && !kept_secret_ids.is_empty() {
            Some(SessionSecretAllow {
                root_session: root_allow.clone(),
                secret_ids: kept_secret_ids.clone(),
            })
        } else {
            None
        };
        let label = if excluded_allow.is_empty() {
            format!("Approved all {} secret reads.", members_allow.len())
        } else {
            let allowed = decisions
                .iter()
                .filter(|d| d.decision == TasksDecision::Allow)
                .count();
            format!(
                "Approved {allowed} and denied {} secret reads.",
                decisions.len() - allowed
            )
        };
        submit_batch(s, tx, bid_allow.clone(), decisions, session_allow, label);
    });

    let footer = row()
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
            text(summary_text)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .min_w(0.0),
        )
        .child(
            row()
                .items_center()
                .gap(8.0)
                .shrink_by(0.0)
                .child(deny_all_btn)
                .child(approve_btn),
        );

    card.child(footer)
}
