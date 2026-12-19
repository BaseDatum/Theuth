//! Single tool-approval card (`ApprovalCard`) + `approvals-level` helpers.
//!
//! Lane: `session-approvals`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/ApprovalCard.tsx`
//! - `crates/desktop/ui/src/components/chat/approvals-level.ts`
//! - `crates/desktop/ui/src/lib/always-ask.ts`

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use rune::{Align, Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, Side, Tx, col, el, row, text};
use serde_json::Value;

use crate::app::State;
pub use crate::composer_meta::approvals_level::{
    AlwaysAskEntry, AlwaysAskScope, ApprovalLevel, ApprovalOption, ApprovalsChoice, ShieldState,
    always_ask_entries, always_ask_summary, always_ask_where, approvals_choice, approvals_off,
    shield_state,
};
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::session::{CardCtx, PendingApproval};
use crate::theme::{Tok, radius, sp, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, button_with, dropdown_menu_item, dropdown_menu_separator,
    dropdown_menu_with,
};
use crate::wire::methods;
use crate::wire::types::{ExplainApprovalsRequest, ExplainRequestMode, TasksDecision};

/// Ephemeral UI state per approval id (deny reason toggle + draft, busy, error, explain request, resolved stamp).
#[derive(Clone, Debug, Default)]
struct ApprovalUiState {
    reason_open: bool,
    reason_text: String,
    busy: bool,
    error: Option<String>,
    explaining_requested: bool,
    resolved_outcome: Option<ResolvedOutcome>,
    always_ask_set: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedOutcome {
    Allowed,
    AllowedSession,
    Denied(Option<String>),
}

thread_local! {
    static APPROVAL_UI: RefCell<BTreeMap<String, ApprovalUiState>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn read_ui(id: &str) -> ApprovalUiState {
    APPROVAL_UI.with(|m| m.borrow().get(id).cloned().unwrap_or_default())
}

fn update_ui(id: &str, f: impl FnOnce(&mut ApprovalUiState)) {
    APPROVAL_UI.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(id.to_owned()).or_default();
        f(entry);
    });
}

// ---------------------------------------------------------------------------
// `approvals-level.ts` & `ApprovalCard.tsx` pure helpers
// ---------------------------------------------------------------------------

/// Dispatch `set_approvals` for `session_id` according to `ApprovalLevel` (`setApprovalsLevel`).
pub fn set_approvals_level(
    s: &mut State,
    session_id: Option<String>,
    level: ApprovalLevel,
    on_done: impl FnOnce(&mut State, Result<crate::wire::types::ApprovalsState, crate::rpc::RpcError>, &mut Tx)
        + Send
        + 'static,
) {
    let (enabled, clear_pin) = match level {
        ApprovalLevel::On => (true, None),
        ApprovalLevel::Off => (false, None),
        ApprovalLevel::Default => (true, Some(true)),
    };
    s.rpc
        .call::<methods::SetApprovals>((session_id, enabled, clear_pin), on_done);
}

/// Shield fallback text when approvals state hasn't loaded yet (`shieldFallback`).
pub fn shield_fallback(owner: Option<&str>, offline: bool) -> String {
    if offline {
        match owner {
            Some(o) if !o.is_empty() => format!("Approvals · {o} offline"),
            _ => "Approvals · offline".to_owned(),
        }
    } else {
        "Approvals".to_owned()
    }
}

/// Relayed-from-owner line shown on approvals forwarded from a remote machine (`relayedLine`).
pub fn relayed_line(owner: Option<&str>, relayed: bool) -> Option<String> {
    if !relayed {
        return None;
    }
    match owner.filter(|o| !o.is_empty()) {
        Some(o) => Some(format!("Relayed from {o}")),
        None => Some("Relayed from another machine".to_owned()),
    }
}

/// Whether this tool can be added to `always_ask` (`offersAlwaysAsk`).
pub fn offers_always_ask(tool: &str) -> bool {
    let trimmed = tool.trim();
    !trimmed.is_empty() && !trimmed.starts_with("secret_")
}

/// Explanation of why a tool triggered an always-ask gate (`alwaysAskWhyText`).
pub fn always_ask_why_text(why: &str, tool: &str) -> Option<String> {
    match why {
        "always_ask_global" => Some(format!(
            "{tool} always asks for every chat (Settings › Approvals)"
        )),
        "always_ask_session" => Some(format!("{tool} always asks for this chat")),
        "always_ask_inherited" => Some(format!("{tool} always asks (inherited from a parent chat)")),
        "environment" | "env_ask_all" => Some("Active environment requires approval".to_owned()),
        other if !other.is_empty() => Some(other.to_owned()),
        _ => None,
    }
}

/// Normalized risk level for badge styling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiskTier {
    Low,
    Medium,
    High,
    Critical,
}

impl RiskTier {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "critical" | "severe" | "extreme" => Self::Critical,
            "high" | "destructive" | "danger" => Self::High,
            "medium" | "mutating" | "moderate" | "write" | "warn" | "warning" => Self::Medium,
            _ => Self::Low,
        }
    }

    pub fn label(self, raw: &str) -> String {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            trimmed.to_ascii_lowercase()
        } else {
            match self {
                Self::Low => "low".to_owned(),
                Self::Medium => "medium".to_owned(),
                Self::High => "high".to_owned(),
                Self::Critical => "critical".to_owned(),
            }
        }
    }
}

fn risk_colors(t: &Tok, tier: RiskTier) -> (Color, Color, Color) {
    match tier {
        RiskTier::Critical => (t.status_danger_fg, t.primary_foreground, t.status_danger_fg),
        RiskTier::High => (
            t.status_danger_bg,
            t.status_danger_fg,
            t.status_danger_border.alpha(0.45),
        ),
        RiskTier::Medium => (
            t.status_warning_bg,
            t.status_warning_fg,
            t.status_warning_border.alpha(0.45),
        ),
        RiskTier::Low => (t.bg_layer_2, t.fg_secondary, t.border_default),
    }
}

fn card_border_color(t: &Tok, tier: RiskTier, env_ask_all: bool, resolved: bool) -> Color {
    if resolved {
        return t.border_subtle;
    }
    if env_ask_all {
        return t.share_amber.alpha(0.6);
    }
    match tier {
        RiskTier::Critical | RiskTier::High => t.status_danger_border.alpha(0.55),
        RiskTier::Medium => t.status_warning_border.alpha(0.55),
        RiskTier::Low => t.border_strong,
    }
}

// ---------------------------------------------------------------------------
// Detail extraction helpers
// ---------------------------------------------------------------------------

struct DiffPreview {
    path: Option<String>,
    removed: Vec<String>,
    added: Vec<String>,
}

fn extract_diff_preview(detail: &Value) -> Option<DiffPreview> {
    let args = detail.get("args").unwrap_or(detail);
    if let (Some(old_s), Some(new_s)) = (
        args.get("old_string")
            .or_else(|| args.get("old_text"))
            .or_else(|| args.get("before"))
            .and_then(Value::as_str),
        args.get("new_string")
            .or_else(|| args.get("new_text"))
            .or_else(|| args.get("after"))
            .and_then(Value::as_str),
    ) {
        let path = args
            .get("path")
            .or_else(|| args.get("file_path"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        return Some(DiffPreview {
            path,
            removed: old_s.lines().take(6).map(str::to_owned).collect(),
            added: new_s.lines().take(6).map(str::to_owned).collect(),
        });
    }
    if let Some(diff) = detail
        .get("diff")
        .or_else(|| args.get("diff"))
        .or_else(|| args.get("patch"))
        .and_then(Value::as_str)
    {
        let mut removed = Vec::new();
        let mut added = Vec::new();
        for line in diff.lines() {
            if let Some(rest) = line.strip_prefix('-') {
                if !rest.starts_with("--") && removed.len() < 6 {
                    removed.push(rest.to_owned());
                }
            } else if let Some(rest) = line.strip_prefix('+') {
                if !rest.starts_with("++") && added.len() < 6 {
                    added.push(rest.to_owned());
                }
            }
        }
        if !removed.is_empty() || !added.is_empty() {
            let path = args
                .get("path")
                .or_else(|| args.get("file_path"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            return Some(DiffPreview {
                path,
                removed,
                added,
            });
        }
    }
    None
}

fn format_command_preview(approval: &PendingApproval) -> Option<String> {
    let detail = &approval.detail;
    let args = detail.get("args").unwrap_or(detail);
    for key in ["command", "cmd", "script", "code", "query", "url", "path"] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    if let Some(obj) = args.as_object() {
        let mut pairs = Vec::new();
        for (k, v) in obj {
            if matches!(
                k.as_str(),
                "old_string"
                    | "new_string"
                    | "diff"
                    | "patch"
                    | "explanation"
                    | "explain"
                    | "resolved"
                    | "outcome"
                    | "env"
                    | "env_name"
                    | "environment"
                    | "pattern"
                    | "why"
                    | "relayed"
                    | "owner"
            ) {
                continue;
            }
            let rendered = match v {
                Value::String(s) => s.clone(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                Value::Null => continue,
                other => other.to_string(),
            };
            if !rendered.is_empty() {
                let short = if rendered.chars().count() > 140 {
                    let prefix: String = rendered.chars().take(140).collect();
                    format!("{prefix}…")
                } else {
                    rendered
                };
                pairs.push(format!("{k}: {short}"));
            }
            if pairs.len() >= 4 {
                break;
            }
        }
        if !pairs.is_empty() {
            return Some(pairs.join("\n"));
        }
    }
    None
}

enum ExplainState {
    None,
    Explaining,
    Ready { text: String, caution: bool },
    Failed(String),
}

fn extract_explain_state(detail: &Value, requested_locally: bool) -> ExplainState {
    if let Some(exp) = detail.get("explanation").or_else(|| detail.get("explain")) {
        if let Some(s) = exp.as_str() {
            if !s.trim().is_empty() {
                return ExplainState::Ready {
                    text: s.trim().to_owned(),
                    caution: detail
                        .get("caution")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
            }
        }
        if let Some(obj) = exp.as_object() {
            let status = obj.get("status").and_then(Value::as_str).unwrap_or("");
            match status {
                "explaining" | "loading" | "pending" => return ExplainState::Explaining,
                "failed" | "error" => {
                    let msg = obj
                        .get("error")
                        .or_else(|| obj.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("Could not explain this tool call.")
                        .to_owned();
                    return ExplainState::Failed(msg);
                }
                _ => {
                    if let Some(txt) = obj
                        .get("text")
                        .or_else(|| obj.get("summary"))
                        .and_then(Value::as_str)
                    {
                        if !txt.trim().is_empty() {
                            let caution = obj
                                .get("caution")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                                || obj.get("flagged").and_then(Value::as_bool).unwrap_or(false);
                            return ExplainState::Ready {
                                text: txt.trim().to_owned(),
                                caution,
                            };
                        }
                    }
                }
            }
        }
    }
    if requested_locally {
        ExplainState::Explaining
    } else {
        ExplainState::None
    }
}

fn extract_resolved_from_detail(detail: &Value) -> Option<ResolvedOutcome> {
    let outcome = detail
        .get("resolved")
        .or_else(|| detail.get("outcome"))
        .and_then(Value::as_str)?;
    match outcome.to_ascii_lowercase().as_str() {
        "allow" | "allowed" => Some(ResolvedOutcome::Allowed),
        "allow_session" | "allowed_session" => Some(ResolvedOutcome::AllowedSession),
        "deny" | "denied" => {
            let reason = detail
                .get("reason")
                .or_else(|| detail.get("deny_reason"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Some(ResolvedOutcome::Denied(reason))
        }
        _ => None,
    }
}

fn format_deadline(expires_ms: u64, now: u64) -> String {
    let rem_ms = expires_ms.saturating_sub(now);
    let secs = rem_ms.div_ceil(1000);
    if secs >= 60 {
        format!("{}m {:02}s left", secs / 60, secs % 60)
    } else {
        format!("{secs}s left")
    }
}

// ---------------------------------------------------------------------------
// RPC dispatchers
// ---------------------------------------------------------------------------

fn resolve_allow(s: &mut State, tx: &mut Tx, id: String, outcome: ResolvedOutcome) {
    update_ui(&id, |u| {
        u.busy = true;
        u.error = None;
    });
    tx.instant();

    let id_cb = id.clone();
    s.rpc
        .call::<methods::ResolveApproval>((id, TasksDecision::Allow), move |s, res, tx| {
            match res {
                Ok(_) => {
                    s.session.approvals.remove(&id_cb);
                    update_ui(&id_cb, |u| {
                        u.busy = false;
                        u.error = None;
                        u.resolved_outcome = Some(outcome);
                    });
                }
                Err(err) => {
                    update_ui(&id_cb, |u| {
                        u.busy = false;
                        u.error = Some(err.message);
                    });
                }
            }
            tx.instant();
        });
}

fn resolve_deny(s: &mut State, tx: &mut Tx, id: String, reason: Option<String>) {
    let clean_reason = reason
        .map(|r| r.trim().to_owned())
        .filter(|r| !r.is_empty());
    update_ui(&id, |u| {
        u.busy = true;
        u.error = None;
    });
    tx.instant();

    let id_cb = id.clone();
    let reason_cb = clean_reason.clone();
    if clean_reason.is_some() {
        s.rpc.call::<methods::ResolveApprovalWithReason>(
            (id, TasksDecision::Deny, clean_reason),
            move |s, res, tx| {
                match res {
                    Ok(_) => {
                        s.session.approvals.remove(&id_cb);
                        update_ui(&id_cb, |u| {
                            u.busy = false;
                            u.error = None;
                            u.reason_open = false;
                            u.resolved_outcome = Some(ResolvedOutcome::Denied(reason_cb));
                        });
                    }
                    Err(err) => {
                        update_ui(&id_cb, |u| {
                            u.busy = false;
                            u.error = Some(err.message);
                        });
                    }
                }
                tx.instant();
            },
        );
    } else {
        s.rpc
            .call::<methods::ResolveApproval>((id, TasksDecision::Deny), move |s, res, tx| {
                match res {
                    Ok(_) => {
                        s.session.approvals.remove(&id_cb);
                        update_ui(&id_cb, |u| {
                            u.busy = false;
                            u.error = None;
                            u.reason_open = false;
                            u.resolved_outcome = Some(ResolvedOutcome::Denied(None));
                        });
                    }
                    Err(err) => {
                        update_ui(&id_cb, |u| {
                            u.busy = false;
                            u.error = Some(err.message);
                        });
                    }
                }
                tx.instant();
            });
    }
}

fn request_explain(s: &mut State, tx: &mut Tx, id: String, force: bool) {
    update_ui(&id, |u| {
        u.explaining_requested = true;
        u.error = None;
    });
    tx.instant();

    let id_cb = id.clone();
    let req = ExplainApprovalsRequest {
        approval_ids: vec![id],
        force: Some(force),
        group_id: None,
        mode: Some(ExplainRequestMode::Each),
    };
    s.rpc
        .call::<methods::ExplainApprovals>((req,), move |_s, res, tx| {
            if let Err(err) = res {
                update_ui(&id_cb, |u| {
                    u.explaining_requested = false;
                    u.error = Some(err.message);
                });
                tx.instant();
            }
        });
}

// ---------------------------------------------------------------------------
// Main frozen view seam
// ---------------------------------------------------------------------------

/// Frozen seam: render a single `ApprovalCard` for `approval`.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    approval: &PendingApproval,
    from: Option<&str>,
) -> El {
    let t = tok(cx);
    let ui = read_ui(&approval.id);
    let card_key = format!("approval:{}", approval.id);
    let tier = RiskTier::parse(&approval.risk);

    let env_name = approval
        .detail
        .get("env")
        .or_else(|| approval.detail.get("env_name"))
        .or_else(|| approval.detail.get("environment"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let env_pattern = approval
        .detail
        .get("pattern")
        .or_else(|| approval.detail.get("allow_pattern"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let why_raw = approval
        .detail
        .get("why")
        .and_then(Value::as_str)
        .unwrap_or("");
    let relayed = approval
        .detail
        .get("relayed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let owner = approval.detail.get("owner").and_then(Value::as_str);

    let resolved = ui
        .resolved_outcome
        .clone()
        .or_else(|| extract_resolved_from_detail(&approval.detail));
    let is_resolved = resolved.is_some();
    let disabled = ctx.read_only || ui.busy || is_resolved;

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, card_border_color(t, tier, env_name.is_some(), is_resolved))
        .clip_rounded(radius::MD);

    // 1. Environment ask-all amber banner.
    if let Some(env_n) = env_name {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(sp(3.0))
                .py(6.0)
                .fill(t.share_amber.alpha(0.14))
                .border_sides([0.0, 0.0, 1.0, 0.0], t.share_amber.alpha(0.35))
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(icons::shield(13.0, t.share_amber).shrink_by(0.0))
                        .child(
                            text(format!("Environment “{env_n}” requires approval"))
                                .font(text_px(11.0, 15.0, weight::MEDIUM))
                                .color(t.share_amber)
                                .min_w(0.0)
                                .grow(1.0)
                                .wrap(),
                        ),
                ),
        );
    }

    // 2. Header row: shield icon + tool name + risk badge + subagent `from` badge + countdown.
    let (risk_bg, risk_fg, risk_border) = risk_colors(t, tier);
    let risk_badge = el()
        .px(6.0)
        .py(1.5)
        .radius(radius::FULL)
        .fill(risk_bg)
        .border(1.0, risk_border)
        .shrink_by(0.0)
        .child(
            text(tier.label(&approval.risk))
                .font(text_px(10.5, 14.0, weight::MEDIUM))
                .color(risk_fg),
        );

    let mut header_left = row()
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .min_w(0.0)
        .grow(1.0)
        .child(
            icons::shield(
                14.0,
                match tier {
                    RiskTier::Critical | RiskTier::High => t.status_danger_fg,
                    RiskTier::Medium => t.status_warning_fg,
                    RiskTier::Low => t.fg_secondary,
                },
            )
            .shrink_by(0.0),
        )
        .child(
            text(approval.tool.clone())
                .font(text_xs_mono(weight::SEMIBOLD))
                .color(t.fg_primary)
                .shrink_by(0.0),
        )
        .child(risk_badge);

    if let Some(origin) = from.filter(|f| !f.trim().is_empty()) {
        header_left = header_left.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(1.5)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .shrink_by(0.0)
                .child(icons::users(11.0, t.fg_tertiary))
                .child(
                    text(format!("from {origin}"))
                        .font(text_px(10.5, 14.0, weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    }

    let mut header_right = row().items_center().gap(6.0).shrink_by(0.0);
    if let Some(exp) = approval.expires_ms {
        let now = now_ms();
        if !is_resolved && exp > now {
            header_right = header_right.child(
                row()
                    .items_center()
                    .gap(3.0)
                    .child(icons::clock(11.0, t.fg_tertiary))
                    .child(
                        text(format_deadline(exp, now))
                            .font(text_px(10.5, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
        }
    }

    card = card.child(
        row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(sp(3.0))
            .py(sp(2.5))
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(header_left)
            .child(header_right),
    );

    // 3. Body: summary, relayed/why meta lines, command/args preview, diff preview, AI explanation.
    let mut body = col()
        .w_full()
        .min_w(0.0)
        .px(sp(3.0))
        .py(sp(2.5))
        .gap(8.0);

    if !approval.summary.trim().is_empty() {
        body = body.child(
            text(approval.summary.clone())
                .font(text_px(13.0, 18.0, weight::MEDIUM))
                .color(t.fg_primary)
                .w_full()
                .wrap(),
        );
    }

    if let Some(relayed_txt) = relayed_line(owner, relayed) {
        body = body.child(
            text(relayed_txt)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );
    }

    if let Some(why_txt) = always_ask_why_text(why_raw, &approval.tool) {
        body = body.child(
            text(why_txt)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    if let Some(cmd_preview) = format_command_preview(approval) {
        body = body.child(
            el()
                .w_full()
                .min_w(0.0)
                .px(sp(2.5))
                .py(sp(2.0))
                .radius(radius::SM)
                .fill(t.bg_page.alpha(0.75))
                .border(1.0, t.border_subtle)
                .child(
                    text(cmd_preview)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap_anywhere(),
                ),
        );
    }

    if let Some(diff) = extract_diff_preview(&approval.detail) {
        let mut diff_box = col()
            .w_full()
            .min_w(0.0)
            .radius(radius::SM)
            .fill(t.bg_page.alpha(0.75))
            .border(1.0, t.border_subtle)
            .clip_rounded(radius::SM);

        if let Some(path) = diff.path {
            diff_box = diff_box.child(
                el()
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(4.0)
                    .fill(t.bg_layer_2.alpha(0.45))
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                    .child(
                        text(path)
                            .font(text_xs_mono(weight::MEDIUM))
                            .color(t.fg_secondary)
                            .w_full()
                            .truncate_fade(),
                    ),
            );
        }

        let mut lines_col = col().w_full().min_w(0.0).py(4.0);
        for line in diff.removed {
            lines_col = lines_col.child(
                el()
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(1.0)
                    .fill(t.status_danger_bg)
                    .child(
                        text(format!("- {line}"))
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.status_danger_fg)
                            .w_full()
                            .wrap_anywhere(),
                    ),
            );
        }
        for line in diff.added {
            lines_col = lines_col.child(
                el()
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(1.0)
                    .fill(t.status_success_bg)
                    .child(
                        text(format!("+ {line}"))
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.status_success_fg)
                            .w_full()
                            .wrap_anywhere(),
                    ),
            );
        }
        body = body.child(diff_box.child(lines_col));
    }

    // AI Explanation state.
    match extract_explain_state(&approval.detail, ui.explaining_requested) {
        ExplainState::Explaining => {
            body = body.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(t.bg_layer_2.alpha(0.4))
                    .looping(LoopSpec::opacity(2.0, 0.0, 0.45, 1.0))
                    .child(icons::sparkles(13.0, t.fg_accent).shrink_by(0.0))
                    .child(
                        text("Explaining what this call will do…")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary)
                            .min_w(0.0)
                            .grow(1.0)
                            .wrap(),
                    ),
            );
        }
        ExplainState::Ready { text: exp_txt, caution } => {
            let (bg, border, fg) = if caution {
                (
                    t.status_warning_bg,
                    t.status_warning_border.alpha(0.4),
                    t.status_warning_fg,
                )
            } else {
                (t.bg_layer_2.alpha(0.35), t.border_subtle, t.fg_secondary)
            };
            body = body.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_start()
                    .gap(6.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(bg)
                    .border(1.0, border)
                    .child(
                        el().pt(1.5).shrink_by(0.0).child(if caution {
                            icons::alert_triangle(13.0, fg)
                        } else {
                            icons::sparkles(13.0, t.fg_accent)
                        }),
                    )
                    .child(
                        text(exp_txt)
                            .font(text_xs(weight::NORMAL))
                            .color(if caution { fg } else { t.fg_primary })
                            .min_w(0.0)
                            .grow(1.0)
                            .wrap(),
                    ),
            );
        }
        ExplainState::Failed(msg) => {
            let id_retry = approval.id.clone();
            body = body.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(t.bg_layer_2.alpha(0.35))
                    .border(1.0, t.border_subtle)
                    .child(
                        text(msg)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .min_w(0.0)
                            .grow(1.0)
                            .wrap(),
                    )
                    .child(
                        button_with(
                            cx,
                            "Retry",
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                .key(format!("{card_key}/retry-explain"))
                                .disabled(is_resolved),
                        )
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            request_explain(s, tx, id_retry.clone(), true);
                        }),
                    ),
            );
        }
        ExplainState::None => {}
    }

    if let Some(ref err_msg) = ui.error {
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
                    text(err_msg.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    card = card.child(body);

    // 4. Resolved stamp OR interactive action bar + optional deny reason input.
    if let Some(outcome) = resolved {
        let (icon, label, fg, bg) = match outcome {
            ResolvedOutcome::Allowed => (
                icons::check_circle_2(13.0, t.status_success_fg),
                "Allowed".to_owned(),
                t.status_success_fg,
                t.status_success_bg,
            ),
            ResolvedOutcome::AllowedSession => (
                icons::check_circle_2(13.0, t.status_success_fg),
                "Allowed for session".to_owned(),
                t.status_success_fg,
                t.status_success_bg,
            ),
            ResolvedOutcome::Denied(Some(reason)) => (
                icons::ban(13.0, t.status_danger_fg),
                format!("Denied — {reason}"),
                t.status_danger_fg,
                t.status_danger_bg,
            ),
            ResolvedOutcome::Denied(None) => (
                icons::ban(13.0, t.status_danger_fg),
                "Denied".to_owned(),
                t.status_danger_fg,
                t.status_danger_bg,
            ),
        };
        return card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(sp(3.0))
                .py(sp(2.0))
                .fill(bg)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(icon.shrink_by(0.0))
                .child(
                    text(label)
                        .font(text_xs(weight::MEDIUM))
                        .color(fg)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    // Optional deny-reason inline input (`Enter` submits, `Escape` cancels).
    if ui.reason_open {
        let input_key = format!("{card_key}/deny-reason-input");
        let id_key = approval.id.clone();
        let id_paste = approval.id.clone();
        let id_submit = approval.id.clone();
        let id_cancel = approval.id.clone();
        let current_reason = ui.reason_text.clone();
        let display_text = if current_reason.is_empty() {
            "Optional reason for denying (Enter to send, Esc to cancel)…".to_owned()
        } else {
            current_reason.clone()
        };
        let placeholder_active = current_reason.is_empty();
        let ik_press = input_key.clone();

        let reason_box = row()
            .key(input_key)
            .min_w(0.0)
            .grow(1.0)
            .h(30.0)
            .items_center()
            .px(8.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(1.0, t.border_default)
            .focus_border(t.fg_accent)
            .focus_ring(2.0, 0.0, t.fg_accent.alpha(0.3))
            .focus_ring_always()
            .focusable(true)
            .cursor(Cursor::Text)
            .label("Reason for denying approval")
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                tx.focus(ik_press.clone(), true);
            })
            .on_paste(move |_s: &mut State, pasted: &str, tx: &mut Tx| {
                let clean = pasted.replace(['\r', '\n'], " ");
                update_ui(&id_paste, |u| u.reason_text.push_str(&clean));
                tx.instant();
            })
            .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                match &ev.key {
                    Key::Escape => {
                        update_ui(&id_key, |u| {
                            u.reason_open = false;
                            u.reason_text.clear();
                        });
                        tx.instant();
                        true
                    }
                    Key::Enter => {
                        let reason = read_ui(&id_key).reason_text;
                        resolve_deny(s, tx, id_key.clone(), Some(reason));
                        true
                    }
                    Key::Backspace => {
                        update_ui(&id_key, |u| {
                            if ev.mods.cmd {
                                u.reason_text.clear();
                            } else {
                                u.reason_text.pop();
                            }
                        });
                        tx.instant();
                        true
                    }
                    Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                        update_ui(&id_key, |u| u.reason_text.push_str(ch));
                        tx.instant();
                        true
                    }
                    _ => false,
                }
            })
            .child(
                text(display_text)
                    .font(text_xs(weight::NORMAL))
                    .color(if placeholder_active {
                        t.fg_tertiary
                    } else {
                        t.fg_primary
                    })
                    .w_full()
                    .truncate_fade(),
            );

        let send_deny_btn = button_with(
            cx,
            "Send denial",
            ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                .key(format!("{card_key}/deny-send"))
                .disabled(disabled),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let reason = read_ui(&id_submit).reason_text;
            resolve_deny(s, tx, id_submit.clone(), Some(reason));
        });

        let cancel_deny_btn = button_with(
            cx,
            "Cancel",
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key(format!("{card_key}/deny-cancel"))
                .disabled(disabled),
        )
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            update_ui(&id_cancel, |u| {
                u.reason_open = false;
                u.reason_text.clear();
            });
            tx.instant();
        });

        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(sp(3.0))
                .py(sp(2.0))
                .fill(t.bg_page.alpha(0.45))
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(reason_box)
                .child(send_deny_btn)
                .child(cancel_deny_btn),
        );
    }

    // Action bar: Allow once | Allow for session | Always allow dropdown | Deny (+ reason) | Explain
    let id_allow = approval.id.clone();
    let allow_once_btn = button_with(
        cx,
        "Allow once",
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key(format!("{card_key}/allow-once"))
            .disabled(disabled)
            .default_button(!disabled && !ui.reason_open),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        resolve_allow(s, tx, id_allow.clone(), ResolvedOutcome::Allowed);
    });

    let id_sess = approval.id.clone();
    let sid_sess = approval.session_id.clone();
    let allow_session_btn = button_with(
        cx,
        "Allow for session",
        ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Sm)
            .key(format!("{card_key}/allow-session"))
            .disabled(disabled),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        let id_inner = id_sess.clone();
        set_approvals_level(
            s,
            Some(sid_sess.clone()),
            ApprovalLevel::Off,
            move |s, _res, tx| {
                resolve_allow(s, tx, id_inner, ResolvedOutcome::AllowedSession);
            },
        );
    });

    // "Always allow" / policy dropdown menu
    let menu_key = format!("{card_key}/always-menu");
    let menu_open = s.ui.is_open(&menu_key);
    let mut entries: Vec<DropdownEntry> = Vec::new();

    if let (Some(env_n), Some(pat)) = (env_name, env_pattern) {
        let sid_pat = approval.session_id.clone();
        let env_str = env_n.to_owned();
        let pat_str = pat.to_owned();
        let id_pat = approval.id.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/env-pattern"),
            format!("Allow `{pat}` in {env_n} for 1h"),
            DropdownMenuItemProps::default(),
            move |s: &mut State, tx: &mut Tx| {
                let id_inner = id_pat.clone();
                s.rpc.call::<methods::AddEnvAllowPattern>(
                    (sid_pat.clone(), env_str.clone(), pat_str.clone(), 3600),
                    move |s, _res, tx| {
                        resolve_allow(s, tx, id_inner, ResolvedOutcome::AllowedSession);
                    },
                );
            },
        )));
    }

    if let Some(env_n) = env_name {
        let sid_env = approval.session_id.clone();
        let env_str = env_n.to_owned();
        let id_env = approval.id.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/env-off"),
            format!("Turn off environment {env_n} for this chat"),
            DropdownMenuItemProps::default(),
            move |s: &mut State, tx: &mut Tx| {
                let id_inner = id_env.clone();
                s.rpc.call::<methods::SetSessionEnvironments>(
                    (sid_env.clone(), env_str.clone(), false, None),
                    move |s, _res, tx| {
                        resolve_allow(s, tx, id_inner, ResolvedOutcome::Allowed);
                    },
                );
            },
        )));
    }

    let id_global_off = approval.id.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        format!("{menu_key}/always-allow-global"),
        "Always allow (turn off approvals globally)",
        DropdownMenuItemProps::default(),
        move |s: &mut State, tx: &mut Tx| {
            let id_inner = id_global_off.clone();
            set_approvals_level(s, None, ApprovalLevel::Off, move |s, _res, tx| {
                resolve_allow(s, tx, id_inner, ResolvedOutcome::AllowedSession);
            });
        },
    )));

    if offers_always_ask(&approval.tool) {
        entries.push(DropdownEntry::Separator(dropdown_menu_separator(cx)));
        let sid_aa = approval.session_id.clone();
        let tool_aa = approval.tool.clone();
        let id_aa = approval.id.clone();
        let next_on = !ui.always_ask_set;
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/always-ask-tool"),
            if ui.always_ask_set {
                format!("Stop always asking for {}", approval.tool)
            } else {
                format!("Always ask for {}", approval.tool)
            },
            DropdownMenuItemProps::default(),
            move |s: &mut State, tx: &mut Tx| {
                let id_inner = id_aa.clone();
                s.rpc.call::<methods::SetAlwaysAsk>(
                    (Some(sid_aa.clone()), tool_aa.clone(), next_on),
                    move |_s, res, tx| {
                        if res.is_ok() {
                            update_ui(&id_inner, |u| u.always_ask_set = next_on);
                            tx.instant();
                        }
                    },
                );
            },
        )));
    }

    let dropdown_trigger = button_with(
        cx,
        row()
            .items_center()
            .gap(4.0)
            .child(
                text("Always allow")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary),
            )
            .child(icons::chevron_down(12.0, t.fg_secondary)),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("{menu_key}/trigger"))
            .disabled(disabled),
    );

    let always_dropdown = dropdown_menu_with(
        cx,
        menu_key,
        menu_open,
        dropdown_trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Top)
            .align(Align::Start)
            .min_width(220.0),
    );

    // Deny button + optional reason toggle
    let id_deny = approval.id.clone();
    let deny_btn = button_with(
        cx,
        "Deny",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("{card_key}/deny"))
            .disabled(disabled),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        resolve_deny(s, tx, id_deny.clone(), None);
    });

    let id_reason_toggle = approval.id.clone();
    let reason_input_focus = format!("{card_key}/deny-reason-input");
    let deny_reason_btn = button_with(
        cx,
        if ui.reason_open { "Hide reason" } else { "Deny with reason…" },
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("{card_key}/deny-reason-toggle"))
            .disabled(disabled),
    )
    .on_press(move |_s: &mut State, tx: &mut Tx| {
        let mut opening = false;
        update_ui(&id_reason_toggle, |u| {
            u.reason_open = !u.reason_open;
            opening = u.reason_open;
        });
        if opening {
            tx.focus_when_shown(reason_input_focus.clone(), true);
        }
        tx.instant();
    });

    let mut right_actions = row().items_center().gap(6.0).shrink_by(0.0);
    if matches!(
        extract_explain_state(&approval.detail, ui.explaining_requested),
        ExplainState::None
    ) {
        let id_exp = approval.id.clone();
        right_actions = right_actions.child(
            button_with(
                cx,
                row()
                    .items_center()
                    .gap(4.0)
                    .child(icons::sparkles(12.0, t.fg_secondary))
                    .child(
                        text("Explain")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary),
                    ),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                    .key(format!("{card_key}/explain"))
                    .disabled(disabled),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                request_explain(s, tx, id_exp.clone(), true);
            }),
        );
    }

    let footer = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .flex_wrap()
        .px(sp(3.0))
        .py(sp(2.5))
        .fill(t.bg_page.alpha(0.35))
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .flex_wrap()
                .min_w(0.0)
                .child(allow_once_btn)
                .child(allow_session_btn)
                .child(always_dropdown)
                .child(deny_btn)
                .child(deny_reason_btn),
        )
        .child(right_actions);

    card.child(footer)
}
