//! Grouped pending approvals card (`ApprovalGroupCard`): collecting countdown,
//! `collapse_after` overflow fold with pinned flagged outliers, per-item selection &
//! override controls, pattern/agent filters, partly-decided 3-segment progress bar,
//! and batch `Allow all` / `Deny all` / `Explain each` actions.
//!
//! Lane: `session-approvals`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/ApprovalGroupCard.tsx`
//! - `crates/desktop/ui/src/store/approval-groups-core.ts`

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use rune::{Cursor, Cx, El, LoopSpec, Tx, col, el, row, text};
use serde_json::Value;

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::session::{CardCtx, PendingApproval};
use crate::theme::{radius, sp, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::methods;
use crate::wire::types::{
    ApprovalBatchDecision, ExplainApprovalsRequest, ExplainRequestMode, TasksDecision,
};

/// Default threshold above which routine rows fold behind `"N more like these"` (`collapse_after`).
pub const DEFAULT_COLLAPSE_AFTER: usize = 5;
/// Number of routine rows shown as preview when folded.
const FOLD_PREVIEW_COUNT: usize = 3;

/// Decision recorded locally for partly-decided group tracking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecidedKind {
    Allowed,
    Denied,
}

#[derive(Clone, Debug, Default)]
struct GroupUiState {
    expanded: bool,
    show_decided: bool,
    deselected: BTreeSet<String>,
    decided: BTreeMap<String, (DecidedKind, String)>,
    busy: bool,
    error: Option<String>,
    explaining_each: bool,
}

thread_local! {
    static GROUP_UI: RefCell<BTreeMap<String, GroupUiState>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn read_group_ui(group_id: &str) -> GroupUiState {
    GROUP_UI.with(|m| m.borrow().get(group_id).cloned().unwrap_or_default())
}

fn update_group_ui(group_id: &str, f: impl FnOnce(&mut GroupUiState)) {
    GROUP_UI.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(group_id.to_owned()).or_default();
        f(entry);
    });
}

// ---------------------------------------------------------------------------
// `approval-groups-core.ts` pure helpers
// ---------------------------------------------------------------------------

/// Compute a short pattern key for a pending approval (`callPattern` in `approval-groups-core.ts`).
pub fn call_pattern(approval: &PendingApproval) -> String {
    let args = approval.detail.get("args").unwrap_or(&approval.detail);
    if matches!(
        approval.tool.as_str(),
        "bash" | "shell" | "run_command" | "exec" | "terminal"
    ) {
        if let Some(cmd) = args
            .get("command")
            .or_else(|| args.get("cmd"))
            .and_then(Value::as_str)
        {
            let first = cmd.split_whitespace().next().unwrap_or("");
            if !first.is_empty() {
                return format!("{} {first}", approval.tool);
            }
        }
    }
    approval.tool.clone()
}

/// Count occurrences of each `call_pattern`, ordered by descending frequency (`patternCounts`).
pub fn pattern_counts(members: &[&PendingApproval]) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for m in members {
        *counts.entry(call_pattern(m)).or_insert(0) += 1;
    }
    let mut out: Vec<(String, usize)> = counts.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Human countdown label for a collecting window (`groupWindowSecsLabel`).
pub fn group_window_secs_label(until_ms: u64, now: u64) -> String {
    let rem_ms = until_ms.saturating_sub(now);
    let secs = rem_ms.div_ceil(1000);
    format!("{secs}s")
}

fn is_flagged(a: &PendingApproval) -> bool {
    let risk = a.risk.to_ascii_lowercase();
    if matches!(risk.as_str(), "high" | "critical" | "destructive") {
        return true;
    }
    if a.detail
        .get("flagged")
        .or_else(|| a.detail.get("outlier"))
        .or_else(|| a.detail.get("caution"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return true;
    }
    a.detail
        .get("explanation")
        .and_then(|e| e.get("caution").or_else(|| e.get("flagged")))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn member_agent_label(a: &PendingApproval) -> Option<String> {
    a.detail
        .get("agent")
        .or_else(|| a.detail.get("from"))
        .or_else(|| a.detail.get("subagent"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn member_summary(a: &PendingApproval) -> String {
    if !a.summary.trim().is_empty() {
        return a.summary.trim().to_owned();
    }
    let args = a.detail.get("args").unwrap_or(&a.detail);
    for key in ["command", "cmd", "path", "url"] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return format!("{}: {trimmed}", a.tool);
            }
        }
    }
    a.tool.clone()
}

fn member_explain_text(a: &PendingApproval) -> Option<(String, bool)> {
    let exp = a.detail.get("explanation").or_else(|| a.detail.get("explain"))?;
    if let Some(s) = exp.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some((trimmed.to_owned(), is_flagged(a)));
        }
    }
    if let Some(obj) = exp.as_object() {
        let txt = obj
            .get("text")
            .or_else(|| obj.get("summary"))
            .and_then(Value::as_str)?
            .trim();
        if !txt.is_empty() {
            let caution = obj
                .get("caution")
                .or_else(|| obj.get("flagged"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            return Some((txt.to_owned(), caution));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// RPC dispatchers
// ---------------------------------------------------------------------------

fn resolve_many(
    s: &mut State,
    tx: &mut Tx,
    group_id: String,
    decisions: Vec<(ApprovalBatchDecision, String)>,
) {
    if decisions.is_empty() {
        return;
    }
    update_group_ui(&group_id, |u| {
        u.busy = true;
        u.error = None;
    });
    tx.instant();

    let gid = group_id.clone();
    let batch: Vec<ApprovalBatchDecision> = decisions.iter().map(|(d, _)| d.clone()).collect();
    let summaries: Vec<(String, TasksDecision, String)> = decisions
        .into_iter()
        .map(|(d, sum)| (d.id, d.decision, sum))
        .collect();

    s.rpc
        .call::<methods::ResolveApprovalBatch>((batch, None), move |s, res, tx| {
            match res {
                Ok(_) => {
                    update_group_ui(&gid, |u| {
                        u.busy = false;
                        u.error = None;
                        for (id, dec, sum) in &summaries {
                            s.session.approvals.remove(id);
                            u.deselected.remove(id);
                            let kind = match dec {
                                TasksDecision::Allow => DecidedKind::Allowed,
                                TasksDecision::Deny => DecidedKind::Denied,
                            };
                            u.decided.insert(id.clone(), (kind, sum.clone()));
                        }
                    });
                }
                Err(err) => {
                    update_group_ui(&gid, |u| {
                        u.busy = false;
                        u.error = Some(err.message);
                    });
                }
            }
            tx.instant();
        });
}

fn resolve_single_in_group(
    s: &mut State,
    tx: &mut Tx,
    group_id: String,
    id: String,
    decision: TasksDecision,
    summary: String,
) {
    resolve_many(
        s,
        tx,
        group_id,
        vec![(
            ApprovalBatchDecision {
                id,
                decision,
                reason: None,
            },
            summary,
        )],
    );
}

fn request_explain_each(s: &mut State, tx: &mut Tx, group_id: String, ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    update_group_ui(&group_id, |u| {
        u.explaining_each = true;
        u.error = None;
    });
    tx.instant();

    let gid = group_id.clone();
    let req = ExplainApprovalsRequest {
        approval_ids: ids,
        force: Some(true),
        group_id: Some(group_id),
        mode: Some(ExplainRequestMode::Each),
    };
    s.rpc
        .call::<methods::ExplainApprovals>((req,), move |_s, res, tx| {
            update_group_ui(&gid, |u| {
                u.explaining_each = false;
                if let Err(err) = res {
                    u.error = Some(err.message);
                }
            });
            tx.instant();
        });
}

// ---------------------------------------------------------------------------
// Frozen view seam
// ---------------------------------------------------------------------------

/// Frozen seam: render an `ApprovalGroupCard` for `group_id`.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, group_id: &str) -> El {
    let t = tok(cx);
    let ui = read_group_ui(group_id);
    let card_key = format!("approval-group:{group_id}");

    let mut members: Vec<&PendingApproval> = s
        .session
        .approvals
        .values()
        .filter(|a| a.group_id.as_deref() == Some(group_id))
        .collect();
    members.sort_by(|a, b| a.id.cmp(&b.id));

    let decided_allowed = ui
        .decided
        .values()
        .filter(|(k, _)| *k == DecidedKind::Allowed)
        .count();
    let decided_denied = ui
        .decided
        .values()
        .filter(|(k, _)| *k == DecidedKind::Denied)
        .count();
    let decided_total = decided_allowed + decided_denied;

    // Fully resolved state.
    if members.is_empty() {
        let note = if decided_total > 0 {
            format!(
                "Resolved group: {decided_allowed} allowed, {decided_denied} denied."
            )
        } else {
            "Approval group resolved.".to_owned()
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
    let collecting_until = members
        .iter()
        .filter_map(|m| {
            m.detail
                .get("collecting_until_ms")
                .or_else(|| m.detail.get("group_until_ms"))
                .and_then(Value::as_u64)
        })
        .max();
    let is_collecting = members
        .iter()
        .any(|m| m.detail.get("sealed").and_then(Value::as_bool) == Some(false))
        || collecting_until.is_some_and(|u| u > now);

    let collapse_after = members
        .first()
        .and_then(|m| m.detail.get("collapse_after").and_then(Value::as_u64))
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_COLLAPSE_AFTER);

    let group_summary = members
        .first()
        .and_then(|m| {
            m.detail
                .get("group_explanation")
                .or_else(|| m.detail.get("group_summary"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut flagged: Vec<&PendingApproval> = Vec::new();
    let mut routine: Vec<&PendingApproval> = Vec::new();
    for m in &members {
        if is_flagged(m) {
            flagged.push(*m);
        } else {
            routine.push(*m);
        }
    }

    let total_pending = members.len();
    let selected_ids: Vec<&PendingApproval> = members
        .iter()
        .copied()
        .filter(|m| !ui.deselected.contains(&m.id))
        .collect();
    let selected_count = selected_ids.len();
    let deselected_count = total_pending.saturating_sub(selected_count);
    let patterns = pattern_counts(&members);
    let can_fold = routine.len() > collapse_after;
    let is_folded = can_fold && !ui.expanded;
    let disabled = ctx.read_only || ui.busy || is_collecting;

    let border_c = if !flagged.is_empty() {
        t.status_danger_border.alpha(0.55)
    } else {
        t.status_warning_border.alpha(0.55)
    };

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, border_c)
        .clip_rounded(radius::MD);

    // State A: Collecting countdown banner.
    if is_collecting {
        let secs = collecting_until
            .map(|u| format!(" ({})", group_window_secs_label(u, now)))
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
                .child(
                    icons::loader_2(13.0, t.status_warning_fg)
                        .looping(LoopSpec::rotation(1.0).essential(true))
                        .shrink_by(0.0),
                )
                .child(
                    text(format!("Collecting related tool calls…{secs}"))
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.status_warning_fg)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    // Header: Shield icon + "{N} approvals waiting" + flagged pill + expand/collapse button.
    let mut header_left = row()
        .items_center()
        .gap(8.0)
        .flex_wrap()
        .min_w(0.0)
        .grow(1.0)
        .child(
            icons::shield(
                15.0,
                if flagged.is_empty() {
                    t.status_warning_fg
                } else {
                    t.status_danger_fg
                },
            )
            .shrink_by(0.0),
        )
        .child(
            text(format!(
                "{total_pending} approval{} waiting",
                if total_pending == 1 { "" } else { "s" }
            ))
            .font(text_px(13.0, 18.0, weight::SEMIBOLD))
            .color(t.fg_primary)
            .shrink_by(0.0),
        );

    if !flagged.is_empty() {
        header_left = header_left.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(1.5)
                .radius(radius::FULL)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border.alpha(0.4))
                .shrink_by(0.0)
                .child(icons::alert_triangle(11.0, t.status_danger_fg))
                .child(
                    text(format!("{} flagged", flagged.len()))
                        .font(text_px(10.5, 14.0, weight::MEDIUM))
                        .color(t.status_danger_fg),
                ),
        );
    }

    let gid_toggle = group_id.to_owned();
    let header_toggle = if can_fold {
        button_with(
            cx,
            row()
                .items_center()
                .gap(4.0)
                .child(
                    text(if ui.expanded { "Collapse" } else { "Review all" })
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary),
                )
                .child(if ui.expanded {
                    icons::chevron_up(13.0, t.fg_tertiary)
                } else {
                    icons::chevron_down(13.0, t.fg_tertiary)
                }),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("{card_key}/toggle-expand")),
        )
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            update_group_ui(&gid_toggle, |u| u.expanded = !u.expanded);
            tx.instant();
        })
    } else {
        el().size(0.0, 0.0)
    };

    card = card.child(
        row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(sp(3.5))
            .py(sp(2.5))
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(header_left)
            .child(header_toggle),
    );

    // Optional AI group summary line.
    if let Some(summary) = group_summary {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_start()
                .gap(6.0)
                .px(sp(3.5))
                .py(sp(2.0))
                .fill(t.bg_layer_2.alpha(0.28))
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(el().pt(1.5).shrink_by(0.0).child(icons::sparkles(13.0, t.fg_accent)))
                .child(
                    text(summary.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_primary)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    // State D: Partly-decided 3-segment progress bar + collapsible decided rows.
    if decided_total > 0 {
        let grand_total = (decided_total + total_pending).max(1) as f32;
        let allow_frac = decided_allowed as f32 / grand_total;
        let deny_frac = decided_denied as f32 / grand_total;
        let track_w = (ctx.pane_width - 48.0).clamp(160.0, 480.0);

        let bar = row()
            .w(track_w)
            .h(5.0)
            .radius(radius::FULL)
            .fill(t.bg_layer_2)
            .clip_rounded(radius::FULL)
            .child(el().w(track_w * allow_frac).h(5.0).fill(t.status_success_fg))
            .child(el().w(track_w * deny_frac).h(5.0).fill(t.status_danger_fg));

        let gid_dec = group_id.to_owned();
        let mut decided_sec = col()
            .w_full()
            .min_w(0.0)
            .px(sp(3.5))
            .py(sp(2.0))
            .gap(6.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        text(format!(
                            "{decided_allowed} allowed · {decided_denied} denied · {total_pending} waiting"
                        ))
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(t.fg_secondary)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                    )
                    .child(
                        button_with(
                            cx,
                            if ui.show_decided { "Hide decided" } else { "Show decided" },
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                .key(format!("{card_key}/toggle-decided")),
                        )
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            update_group_ui(&gid_dec, |u| u.show_decided = !u.show_decided);
                            tx.instant();
                        }),
                    ),
            )
            .child(bar);

        if ui.show_decided {
            for (dec_id, (kind, sum)) in &ui.decided {
                let (ic, fg) = match kind {
                    DecidedKind::Allowed => {
                        (icons::check_circle_2(12.0, t.status_success_fg), t.status_success_fg)
                    }
                    DecidedKind::Denied => (icons::ban(12.0, t.status_danger_fg), t.status_danger_fg),
                };
                decided_sec = decided_sec.child(
                    row()
                        .key(format!("{card_key}/decided/{dec_id}"))
                        .w_full()
                        .min_w(0.0)
                        .items_center()
                        .gap(6.0)
                        .opacity(0.75)
                        .child(ic.shrink_by(0.0))
                        .child(
                            text(sum.clone())
                                .font(text_xs_mono(weight::NORMAL))
                                .color(fg)
                                .min_w(0.0)
                                .grow(1.0)
                                .truncate_fade(),
                        ),
                );
            }
        }
        card = card.child(decided_sec);
    }

    // State C select bar (shown when expanded or not folded and multiple items).
    if !is_folded && total_pending > 1 {
        let all_selected = deselected_count == 0;
        let none_selected = selected_count == 0;
        let all_ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
        let gid_sel = group_id.to_owned();

        let tri_box = el()
            .size(15.0, 15.0)
            .radius(4.0)
            .fill(if all_selected || !none_selected {
                t.primary
            } else {
                t.bg_page
            })
            .border(
                1.0,
                if all_selected || !none_selected {
                    t.primary
                } else {
                    t.border_strong
                },
            )
            .items_center()
            .justify_center()
            .shrink_by(0.0)
            .child(if all_selected {
                icons::check(11.0, t.primary_foreground)
            } else if !none_selected {
                icons::minus(11.0, t.primary_foreground)
            } else {
                el().size(0.0, 0.0)
            });

        let mut select_bar = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .flex_wrap()
            .px(sp(3.5))
            .py(6.0)
            .fill(t.bg_page.alpha(0.35))
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(
                row()
                    .key(format!("{card_key}/select-all"))
                    .items_center()
                    .gap(6.0)
                    .cursor(if disabled {
                        Cursor::Default
                    } else {
                        Cursor::Pointer
                    })
                    .focusable(!disabled)
                    .press_on_return()
                    .label("Select or deselect all approvals")
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        if disabled {
                            return;
                        }
                        update_group_ui(&gid_sel, |u| {
                            if all_selected {
                                for id in &all_ids {
                                    u.deselected.insert(id.clone());
                                }
                            } else {
                                u.deselected.clear();
                            }
                        });
                        tx.instant();
                    })
                    .child(tri_box)
                    .child(
                        text(format!("{selected_count}/{total_pending} selected"))
                            .font(text_px(11.0, 15.0, weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
            );

        // Pattern quick-toggle chips.
        for (pat, count) in &patterns {
            if patterns.len() <= 1 {
                break;
            }
            let pat_ids: Vec<String> = members
                .iter()
                .filter(|m| call_pattern(m) == *pat)
                .map(|m| m.id.clone())
                .collect();
            let all_pat_sel = pat_ids.iter().all(|id| !ui.deselected.contains(id));
            let gid_p = group_id.to_owned();
            select_bar = select_bar.child(
                row()
                    .key(format!("{card_key}/pat/{pat}"))
                    .items_center()
                    .gap(4.0)
                    .px(6.0)
                    .py(2.0)
                    .radius(radius::FULL)
                    .fill(if all_pat_sel {
                        t.bg_layer_2
                    } else {
                        t.bg_page
                    })
                    .border(1.0, t.border_subtle)
                    .cursor(if disabled {
                        Cursor::Default
                    } else {
                        Cursor::Pointer
                    })
                    .focusable(!disabled)
                    .press_on_return()
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        if disabled {
                            return;
                        }
                        update_group_ui(&gid_p, |u| {
                            if all_pat_sel {
                                for id in &pat_ids {
                                    u.deselected.insert(id.clone());
                                }
                            } else {
                                for id in &pat_ids {
                                    u.deselected.remove(id);
                                }
                            }
                        });
                        tx.instant();
                    })
                    .child(
                        text(format!("{pat} ×{count}"))
                            .font(text_px(10.5, 14.0, weight::NORMAL))
                            .color(if all_pat_sel {
                                t.fg_primary
                            } else {
                                t.fg_tertiary
                            }),
                    ),
            );
        }

        card = card.child(select_bar);
    }

    // Body rows: pinned flagged outliers first, then routine items (folded or expanded).
    let mut rows_col = col()
        .w_full()
        .min_w(0.0)
        .px(sp(3.5))
        .py(sp(2.0))
        .gap(6.0);

    // Always show flagged outliers pinned at top outside the fold.
    for m in &flagged {
        rows_col = rows_col.child(render_member_row(
            cx,
            &card_key,
            group_id,
            m,
            true,
            !ui.deselected.contains(&m.id),
            !is_folded,
            disabled,
        ));
    }

    if is_folded {
        // State B: show first FOLD_PREVIEW_COUNT routine rows + "N more like these" fold button with pattern chips.
        for m in routine.iter().take(FOLD_PREVIEW_COUNT) {
            rows_col = rows_col.child(render_member_row(
                cx,
                &card_key,
                group_id,
                m,
                false,
                !ui.deselected.contains(&m.id),
                false,
                disabled,
            ));
        }

        let hidden_count = routine.len().saturating_sub(FOLD_PREVIEW_COUNT);
        if hidden_count > 0 {
            let gid_open = group_id.to_owned();
            let mut pat_chips = row().items_center().gap(4.0).flex_wrap().min_w(0.0);
            for (pat, count) in patterns.iter().take(4) {
                pat_chips = pat_chips.child(
                    el()
                        .px(6.0)
                        .py(1.0)
                        .radius(radius::FULL)
                        .fill(t.bg_layer_2)
                        .child(
                            text(format!("{pat} ×{count}"))
                                .font(text_px(10.0, 14.0, weight::NORMAL))
                                .color(t.fg_secondary),
                        ),
                );
            }

            rows_col = rows_col.child(
                row()
                    .key(format!("{card_key}/fold-more"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .flex_wrap()
                    .px(10.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(t.bg_page.alpha(0.55))
                    .border(1.0, t.border_subtle)
                    .hover_fill(t.bg_layer_2.alpha(0.55))
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .label(format!("Show {hidden_count} more approvals"))
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        update_group_ui(&gid_open, |u| u.expanded = true);
                        tx.instant();
                    })
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .child(icons::chevron_right(13.0, t.fg_tertiary))
                            .child(
                                text(format!("{hidden_count} more like these"))
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.fg_secondary),
                            ),
                    )
                    .child(pat_chips),
            );
        }
    } else {
        for m in &routine {
            rows_col = rows_col.child(render_member_row(
                cx,
                &card_key,
                group_id,
                m,
                false,
                !ui.deselected.contains(&m.id),
                true,
                disabled,
            ));
        }
    }

    card = card.child(rows_col);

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

    // Footer actions:
    // - Allow all / Allow K selected
    // - Allow routine, deny flagged (when both flagged and routine exist)
    // - Deny other M (when partial selection)
    // - Deny all
    // - Explain each
    let mut footer_left = row().items_center().gap(6.0).flex_wrap().min_w(0.0);

    // Primary allow button
    let allow_label = if deselected_count == 0 {
        format!("Allow all {total_pending}")
    } else {
        format!("Allow {selected_count} selected")
    };
    let gid_allow = group_id.to_owned();
    let selected_decisions: Vec<(ApprovalBatchDecision, String)> = selected_ids
        .iter()
        .map(|m| {
            (
                ApprovalBatchDecision {
                    id: m.id.clone(),
                    decision: TasksDecision::Allow,
                    reason: None,
                },
                member_summary(m),
            )
        })
        .collect();

    footer_left = footer_left.child(
        button_with(
            cx,
            allow_label,
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                .key(format!("{card_key}/allow-primary"))
                .disabled(disabled || selected_count == 0)
                .default_button(!disabled && selected_count > 0),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            resolve_many(s, tx, gid_allow.clone(), selected_decisions.clone());
        }),
    );

    // "Allow routine, deny flagged" when outliers exist alongside routine calls.
    if !flagged.is_empty() && !routine.is_empty() {
        let gid_split = group_id.to_owned();
        let split_decisions: Vec<(ApprovalBatchDecision, String)> = members
            .iter()
            .map(|m| {
                let dec = if is_flagged(m) {
                    TasksDecision::Deny
                } else {
                    TasksDecision::Allow
                };
                (
                    ApprovalBatchDecision {
                        id: m.id.clone(),
                        decision: dec,
                        reason: if dec == TasksDecision::Deny {
                            Some("flagged outlier denied".to_owned())
                        } else {
                            None
                        },
                    },
                    member_summary(m),
                )
            })
            .collect();
        footer_left = footer_left.child(
            button_with(
                cx,
                "Allow routine, deny flagged",
                ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Sm)
                    .key(format!("{card_key}/allow-routine-deny-flagged"))
                    .disabled(disabled),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                resolve_many(s, tx, gid_split.clone(), split_decisions.clone());
            }),
        );
    }

    // "Deny other M" when partially deselected.
    if deselected_count > 0 && selected_count > 0 {
        let gid_other = group_id.to_owned();
        let other_decisions: Vec<(ApprovalBatchDecision, String)> = members
            .iter()
            .filter(|m| ui.deselected.contains(&m.id))
            .map(|m| {
                (
                    ApprovalBatchDecision {
                        id: m.id.clone(),
                        decision: TasksDecision::Deny,
                        reason: Some("deselected by owner".to_owned()),
                    },
                    member_summary(m),
                )
            })
            .collect();
        footer_left = footer_left.child(
            button_with(
                cx,
                format!("Deny other {deselected_count}"),
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("{card_key}/deny-other"))
                    .disabled(disabled),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                resolve_many(s, tx, gid_other.clone(), other_decisions.clone());
            }),
        );
    }

    // "Deny all"
    let gid_deny = group_id.to_owned();
    let deny_all_decisions: Vec<(ApprovalBatchDecision, String)> = members
        .iter()
        .map(|m| {
            (
                ApprovalBatchDecision {
                    id: m.id.clone(),
                    decision: TasksDecision::Deny,
                    reason: None,
                },
                member_summary(m),
            )
        })
        .collect();
    footer_left = footer_left.child(
        button_with(
            cx,
            "Deny all",
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("{card_key}/deny-all"))
                .disabled(disabled),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            resolve_many(s, tx, gid_deny.clone(), deny_all_decisions.clone());
        }),
    );

    // Right side: "Explain each"
    let gid_exp = group_id.to_owned();
    let all_ids_exp: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    let explain_btn = button_with(
        cx,
        row()
            .items_center()
            .gap(4.0)
            .child(if ui.explaining_each {
                icons::loader_2(12.0, t.fg_accent)
                    .looping(LoopSpec::rotation(1.0).essential(true))
            } else {
                icons::sparkles(12.0, t.fg_secondary)
            })
            .child(
                text(if ui.explaining_each {
                    "Explaining…"
                } else {
                    "Explain each"
                })
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary),
            ),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("{card_key}/explain-each"))
            .disabled(disabled || ui.explaining_each),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        request_explain_each(s, tx, gid_exp.clone(), all_ids_exp.clone());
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
            .child(footer_left)
            .child(explain_btn),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_member_row(
    cx: &Cx<State>,
    card_key: &str,
    group_id: &str,
    member: &PendingApproval,
    flagged: bool,
    selected: bool,
    show_checkbox: bool,
    disabled: bool,
) -> El {
    let t = tok(cx);
    let summary = member_summary(member);
    let agent = member_agent_label(member);
    let explain = member_explain_text(member);

    let mut content_col = col().min_w(0.0).grow(1.0).gap(3.0);

    let mut top_line = row().items_center().gap(6.0).flex_wrap().min_w(0.0);
    if flagged {
        top_line = top_line.child(icons::alert_triangle(12.0, t.status_danger_fg).shrink_by(0.0));
    }
    top_line = top_line.child(
        text(member.tool.clone())
            .font(text_xs_mono(weight::SEMIBOLD))
            .color(if flagged {
                t.status_danger_fg
            } else {
                t.fg_primary
            })
            .shrink_by(0.0),
    );
    if let Some(ag) = agent {
        top_line = top_line.child(
            el()
                .px(5.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .child(
                    text(ag)
                        .font(text_px(10.0, 13.0, weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    }
    content_col = content_col.child(top_line).child(
        text(summary.clone())
            .font(text_xs_mono(weight::NORMAL))
            .color(if selected {
                t.fg_primary
            } else {
                t.fg_tertiary
            })
            .w_full()
            .wrap_anywhere(),
    );

    if let Some((exp_txt, caution)) = explain {
        content_col = content_col.child(
            text(exp_txt)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(if caution {
                    t.status_warning_fg
                } else {
                    t.fg_secondary
                })
                .w_full()
                .wrap(),
        );
    }

    let mut row_el = row()
        .key(format!("{card_key}/row/{}", member.id))
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(radius::SM)
        .fill(if flagged {
            t.status_danger_bg.alpha(0.55)
        } else {
            t.bg_page.alpha(0.55)
        })
        .border(
            1.0,
            if flagged {
                t.status_danger_border.alpha(0.4)
            } else {
                t.border_subtle
            },
        );

    if show_checkbox {
        let gid_cb = group_id.to_owned();
        let mid_cb = member.id.clone();
        let checkbox = el()
            .key(format!("{card_key}/cb/{}", member.id))
            .mt(2.0)
            .size(15.0, 15.0)
            .radius(4.0)
            .fill(if selected { t.primary } else { t.bg_page })
            .border(1.0, if selected { t.primary } else { t.border_strong })
            .items_center()
            .justify_center()
            .shrink_by(0.0)
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .focusable(!disabled)
            .press_on_return()
            .label(format!("Toggle {}", member.tool))
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                if disabled {
                    return;
                }
                update_group_ui(&gid_cb, |u| {
                    if !u.deselected.remove(&mid_cb) {
                        u.deselected.insert(mid_cb.clone());
                    }
                });
                tx.instant();
            })
            .child(if selected {
                icons::check(11.0, t.primary_foreground)
            } else {
                el().size(0.0, 0.0)
            });
        row_el = row_el.child(checkbox);
    }

    row_el = row_el.child(content_col);

    // Inline quick Allow/Deny overrides on flagged rows or when expanded.
    if flagged || show_checkbox {
        let gid_a = group_id.to_owned();
        let mid_a = member.id.clone();
        let sum_a = summary.clone();
        let gid_d = group_id.to_owned();
        let mid_d = member.id.clone();
        let sum_d = summary;

        row_el = row_el.child(
            row()
                .items_center()
                .gap(4.0)
                .shrink_by(0.0)
                .child(
                    button_with(
                        cx,
                        "Allow",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("{card_key}/row-allow/{}", member.id))
                            .disabled(disabled),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        resolve_single_in_group(
                            s,
                            tx,
                            gid_a.clone(),
                            mid_a.clone(),
                            TasksDecision::Allow,
                            sum_a.clone(),
                        );
                    }),
                )
                .child(
                    button_with(
                        cx,
                        "Deny",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("{card_key}/row-deny/{}", member.id))
                            .disabled(disabled),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        resolve_single_in_group(
                            s,
                            tx,
                            gid_d.clone(),
                            mid_d.clone(),
                            TasksDecision::Deny,
                            sum_d.clone(),
                        );
                    }),
                ),
        );
    }

    row_el
}
