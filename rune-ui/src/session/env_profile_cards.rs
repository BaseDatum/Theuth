//! Ports of:
//! - `crates/desktop/ui/src/components/environments/EnvDraftCard.tsx`
//! - `crates/desktop/ui/src/components/environments/EnvLoginCard.tsx`
//! - `crates/desktop/ui/src/components/environments/EnvRequestCard.tsx` (`EnvRequestCard` & `EnvRequestApproval`)
//! - `crates/desktop/ui/src/components/environments/AccessRequestCard.tsx`
//! - `crates/desktop/ui/src/components/environments/{Badges.tsx,helpers.ts}`
//! - `crates/desktop/ui/src/components/profiles/{ProfileDraftCard.tsx,profile-draft.ts,format.ts}`
//! - `MessageTool.tsx` env & profile draft dispatch branches
//!
//! RPCs wired:
//! - `ApproveEnvironment`
//! - `RunEnvironmentLogin`, `CheckEnvironmentLogins`
//! - `ResolveAccessRequest`, `AddEnvAllowPattern`, `RevokeEnvAllowPattern`
//! - `ProfileDraftDecide`
//!
//! Decoupling invariant: never imports `trellis`.

use rune::{Color, Cursor, Cx, El, ScrollSpec, TextStyle, Tx, col, el, row, text};
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::panes::{DropEdge, TileKind};
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::theme::{Tok, font, tok};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, button_with, text_sm_medium, text_xs, text_xs_medium,
};
use crate::wire::{methods, types};

// ---------------------------------------------------------------------------
// Typography & badge helpers (`environments/Badges.tsx`, `profiles/format.ts`)
// ---------------------------------------------------------------------------

fn text_11(weight: f32) -> TextStyle {
    TextStyle::new(11.0, weight).lh(15.0).family(font::SANS)
}

fn text_11_mono(weight: f32) -> TextStyle {
    TextStyle::new(11.0, weight).lh(15.0).family(font::MONO)
}

fn text_12_mono(weight: f32) -> TextStyle {
    TextStyle::new(12.0, weight).lh(16.0).family(font::MONO)
}

fn extract_output_text(output: &Option<Value>) -> Option<String> {
    let val = output.as_ref()?;
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => {
            if let Some(s) = map.get("output").and_then(Value::as_str) {
                return Some(s.to_owned());
            }
            if let Some(s) = map.get("text").and_then(Value::as_str) {
                return Some(s.to_owned());
            }
            serde_json::to_string(val).ok()
        }
        other => serde_json::to_string(other).ok(),
    }
}

fn is_tool_error(status: ToolStatus, output: &Option<Value>) -> bool {
    status == ToolStatus::Error
        || output
            .as_ref()
            .and_then(|o| o.get("isError").or_else(|| o.get("is_error")))
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

fn pill_badge(
    label: impl Into<String>,
    fg: Color,
    bg: Color,
    border: Color,
    icon: Option<El>,
) -> El {
    let mut r = row()
        .items_center()
        .gap(4.0)
        .px(7.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg)
        .border(1.0, border)
        .shrink();
    if let Some(ic) = icon {
        r = r.child(ic);
    }
    r.child(text(label.into()).font(text_11(500.0)).color(fg))
}

fn env_color_dot(t: &Tok, color: &str) -> El {
    let c = match color {
        "blue" => t.project_lapis,
        "green" => t.project_malachite,
        "orange" => t.share_amber,
        "red" => t.project_carnelian,
        "purple" => t.project_plum,
        _ => t.fg_tertiary,
    };
    el().w(8.0).h(8.0).radius(4.0).fill(c).shrink()
}

fn env_status_badge(t: &Tok, status: &str) -> El {
    match status {
        "approved" => pill_badge(
            "approved",
            t.status_success_fg,
            t.status_success_bg,
            t.status_success_border,
            None,
        ),
        "archived" => pill_badge(
            "archived",
            t.fg_tertiary,
            t.bg_layer_2.alpha(0.7),
            t.border_subtle,
            Some(icons::archive(10.0, t.fg_tertiary)),
        ),
        other => pill_badge(
            other,
            t.fg_secondary,
            t.bg_layer_2,
            t.border_strong,
            None,
        ),
    }
}

fn env_rules_badge(t: &Tok, rules: &str) -> El {
    match rules {
        "ask_all" => pill_badge(
            "ask all",
            t.share_amber,
            t.status_warning_bg,
            t.share_amber.alpha(0.6),
            None,
        ),
        "read_only" => pill_badge(
            "read only",
            t.status_warning_fg,
            t.status_warning_bg,
            t.status_warning_border,
            None,
        ),
        "ask_writes" => pill_badge(
            "ask writes",
            t.fg_primary,
            t.bg_layer_2,
            t.border_strong,
            None,
        ),
        _ => pill_badge(
            "normal",
            t.fg_secondary,
            Color::TRANSPARENT,
            t.border_subtle,
            None,
        ),
    }
}

fn env_fence_badge(t: &Tok, fence: &str) -> El {
    match fence {
        "strict" => pill_badge(
            "network: listed hosts only",
            t.project_plum,
            t.project_plum.alpha(0.12),
            t.project_plum.alpha(0.55),
            Some(icons::lock(10.0, t.project_plum)),
        ),
        "standard" => pill_badge(
            "network: public only (no LAN)",
            t.status_info_fg,
            t.status_info_bg,
            t.status_info_border,
            Some(icons::shield_check(10.0, t.status_info_fg)),
        ),
        _ => pill_badge(
            "network: normal",
            t.fg_secondary,
            Color::TRANSPARENT,
            t.border_subtle,
            Some(icons::globe(10.0, t.fg_secondary)),
        ),
    }
}

fn env_guard_badge(t: &Tok, guard: &str) -> Option<El> {
    let label = match guard {
        "sandboxed" => "Sandboxed",
        "vm" => "VM",
        _ => return None,
    };
    Some(pill_badge(
        label,
        t.status_info_fg,
        t.status_info_bg,
        t.status_info_border,
        Some(icons::shield(10.0, t.status_info_fg)),
    ))
}

fn env_checks_badge(t: &Tok, passed: Option<bool>) -> El {
    match passed {
        None => text("untested").font(text_11(400.0)).color(t.fg_tertiary),
        Some(true) => row()
            .items_center()
            .gap(4.0)
            .child(icons::check(12.0, t.status_success_fg))
            .child(
                text("checks passed")
                    .font(text_11(500.0))
                    .color(t.status_success_fg),
            ),
        Some(false) => row()
            .items_center()
            .gap(4.0)
            .child(icons::x(12.0, t.status_danger_fg))
            .child(
                text("checks failed")
                    .font(text_11(500.0))
                    .color(t.status_danger_fg),
            ),
    }
}

fn inspect_drawer(t: &Tok, input: &Value, output: &Option<Value>) -> El {
    let payload = json!({
        "input": input,
        "output": output,
    });
    let pretty = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
    col()
        .w_full()
        .max_h(200.0)
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(
            text(pretty)
                .font(text_11_mono(400.0))
                .color(t.fg_secondary)
                .w_full()
                .wrap()
                .selectable(true),
        )
}

/// Port of `environments/helpers.ts:formatLoginRemaining`.
pub fn format_login_remaining(expires_at_ms: i64, now_ms: i64) -> String {
    let remaining_ms = expires_at_ms - now_ms;
    if remaining_ms <= 0 {
        return "expired".to_owned();
    }
    let total_secs = (remaining_ms + 999) / 1000;
    if total_secs < 60 {
        return format!("{total_secs}s");
    }
    let total_mins = (total_secs + 59) / 60;
    if total_mins < 60 {
        return format!("{total_mins}m");
    }
    let total_hours = total_mins / 60;
    let mins = total_mins % 60;
    if total_hours < 24 {
        return if mins > 0 {
            format!("{total_hours}h {mins}m")
        } else {
            format!("{total_hours}h")
        };
    }
    let days = total_hours / 24;
    let rem_hours = total_hours % 24;
    if rem_hours > 0 {
        format!("{days}d {rem_hours}h")
    } else {
        format!("{days}d")
    }
}

/// Port of `profiles/format.ts:formatTokens`.
pub fn format_tokens(n: u64) -> String {
    if n < 1000 {
        return format!("{n} tok");
    }
    if n < 1_000_000 {
        let scaled = ((n as f64 / 1000.0) * 10.0).round() / 10.0;
        if scaled >= 1000.0 {
            return format!("{:.1}M tok", scaled / 1000.0);
        }
        if (scaled - scaled.round()).abs() < 0.05 {
            return format!("{}k tok", scaled.round() as u64);
        }
        return format!("{scaled:.1}k tok");
    }
    let scaled = ((n as f64 / 1_000_000.0) * 10.0).round() / 10.0;
    format!("{scaled:.1}M tok")
}

fn group_label(id: &str) -> String {
    let clean = id.trim().strip_prefix("cat:").unwrap_or(id.trim());
    let words = clean.replace(['_', '-'], " ");
    let mut chars = words.trim().chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => id.to_owned(),
    }
}

fn group_state_label(st: &str) -> &'static str {
    match st {
        "included" => "Included",
        "on_request" => "On request",
        "off" => "Off",
        _ => "On request",
    }
}

fn access_item_kind_label(kind: &str) -> String {
    match kind.trim().to_ascii_lowercase().as_str() {
        "vault_secret" => "Vault secret".to_owned(),
        "external_secret" => "External secret".to_owned(),
        "aws_profile" => "AWS profile".to_owned(),
        "kube_context" => "Kube context".to_owned(),
        "ssh_key" => "SSH key".to_owned(),
        "gcloud_config" => "gcloud config".to_owned(),
        "azure" => "Azure".to_owned(),
        "docker_auth" => "Docker auth".to_owned(),
        "git_host" => "Git host".to_owned(),
        "env_secret" => "Env secret".to_owned(),
        "mcp_server" => "MCP server".to_owned(),
        "host" => "Host".to_owned(),
        "path" => "Path".to_owned(),
        "environment" => "Environment".to_owned(),
        other if !other.is_empty() => other.to_owned(),
        _ => "Item".to_owned(),
    }
}

fn format_widens_line(env: &str, widens: &[String]) -> Option<String> {
    let clean: Vec<&str> = widens
        .iter()
        .map(|w| w.trim())
        .filter(|w| !w.is_empty())
        .collect();
    if clean.is_empty() {
        return None;
    }
    if clean.len() == 1 {
        return Some(format!("Adds to {}", clean[0]));
    }
    if clean.len() == 2 {
        return Some(format!("Adds to {} and its child {}", clean[0], clean[1]));
    }
    let target = env.trim();
    let suffix = if !target.is_empty() && clean.last() != Some(&target) {
        format!(" -> {target}")
    } else {
        String::new()
    };
    Some(format!("Widens {}{}", clean.join(" -> "), suffix))
}

fn format_primitive_summary(val: &Value) -> Option<String> {
    let obj = val.as_object()?;
    let kind = obj.get("kind").and_then(Value::as_str)?;
    Some(match kind {
        "secret" => {
            let k = obj.get("key").and_then(Value::as_str).unwrap_or("?");
            let r = obj.get("ref").and_then(Value::as_str).unwrap_or("?");
            format!("secret {k} = {r}")
        }
        "var" => format!("var {}", obj.get("key").and_then(Value::as_str).unwrap_or("?")),
        "file" => {
            let f = obj.get("filename").and_then(Value::as_str).unwrap_or("?");
            if let Some(e) = obj.get("env").and_then(Value::as_str) {
                format!("file {f} ({e})")
            } else {
                format!("file {f}")
            }
        }
        "path" => {
            let g = obj.get("glob").and_then(Value::as_str).unwrap_or("?");
            let a = obj.get("access").and_then(Value::as_str).unwrap_or("read");
            format!("path {g} ({a})")
        }
        "host" => format!("host {}", obj.get("rule").and_then(Value::as_str).unwrap_or("?")),
        "mcp" => format!("mcp {}", obj.get("server").and_then(Value::as_str).unwrap_or("?")),
        "login" => format!("login {}", obj.get("name").and_then(Value::as_str).unwrap_or("?")),
        "socket" => format!("socket {}", obj.get("path").and_then(Value::as_str).unwrap_or("?")),
        "keychain" => "keychain".to_owned(),
        other => other.to_owned(),
    })
}

fn summarize_primitive_counts_val(val: Option<&Value>) -> String {
    let Some(obj) = val.and_then(Value::as_object) else {
        return "draft".to_owned();
    };
    let order = [
        ("var", "var", "vars"),
        ("secret", "secret", "secrets"),
        ("file", "file", "files"),
        ("path", "path", "paths"),
        ("host", "host", "hosts"),
        ("mcp", "MCP", "MCP"),
        ("login", "sign-in", "sign-ins"),
        ("socket", "socket", "sockets"),
        ("keychain", "keychain", "keychain"),
    ];
    let mut parts = Vec::new();
    for (k, sing, plur) in order {
        let n = obj.get(k).and_then(Value::as_u64).unwrap_or(0);
        if n > 0 {
            parts.push(format!("{n} {}", if n == 1 { sing } else { plur }));
        }
    }
    if parts.is_empty() {
        "no primitives".to_owned()
    } else {
        parts.join(" · ")
    }
}

// ---------------------------------------------------------------------------
// 1. EnvDraftCard (`env_draft`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct DraftEnvRow {
    name: String,
    title: String,
    color: String,
    status: String,
    guard: String,
    rules: String,
    fence: String,
    checks_passed: Option<bool>,
    counts_summary: String,
}

fn parse_env_draft(input: &Value, output: Option<&str>) -> (Vec<DraftEnvRow>, Option<String>) {
    let mut summary = input
        .get("summary")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut rows: Vec<DraftEnvRow> = Vec::new();

    if let Some(out) = output {
        if let Ok(val) = serde_json::from_str::<Value>(out.trim()) {
            if let Some(obj) = val.as_object() {
                if let Some(s) = obj.get("summary").and_then(Value::as_str) {
                    summary = Some(s.to_owned());
                }
                if let Some(arr) = obj.get("drafts").and_then(Value::as_array) {
                    for d in arr {
                        let Some(o) = d.as_object() else { continue };
                        let Some(name) = o.get("name").and_then(Value::as_str) else { continue };
                        let title = o
                            .get("title")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(name)
                            .to_owned();
                        let color = o
                            .get("color")
                            .and_then(Value::as_str)
                            .unwrap_or("neutral")
                            .to_owned();
                        let status = o
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("draft")
                            .to_owned();
                        let guard = o
                            .get("guard")
                            .and_then(Value::as_str)
                            .unwrap_or("sandboxed")
                            .to_owned();
                        let rules = o
                            .get("rules")
                            .or_else(|| o.get("policy").and_then(|p| p.get("rules")))
                            .and_then(Value::as_str)
                            .unwrap_or("normal")
                            .to_owned();
                        let fence = o
                            .get("fence")
                            .or_else(|| o.get("policy").and_then(|p| p.get("fence")))
                            .and_then(Value::as_str)
                            .unwrap_or("open")
                            .to_owned();
                        let checks_passed = o
                            .get("checks_passed")
                            .and_then(Value::as_bool)
                            .or_else(|| {
                                o.get("checks")
                                    .and_then(|c| c.get("passed"))
                                    .and_then(Value::as_bool)
                            });
                        let counts_summary = summarize_primitive_counts_val(
                            o.get("counts").or_else(|| o.get("primitive_counts")),
                        );
                        rows.push(DraftEnvRow {
                            name: name.to_owned(),
                            title,
                            color,
                            status,
                            guard,
                            rules,
                            fence,
                            checks_passed,
                            counts_summary,
                        });
                    }
                }
            }
        }
    }

    if rows.is_empty() {
        let mut names = Vec::new();
        if let Some(arr) = input.get("names").and_then(Value::as_array) {
            for v in arr {
                if let Some(n) = v.as_str() {
                    names.push(n.to_owned());
                }
            }
        } else if let Some(n) = input.get("name").and_then(Value::as_str) {
            names.push(n.to_owned());
        }
        for name in names {
            rows.push(DraftEnvRow {
                title: name.clone(),
                name,
                color: "neutral".to_owned(),
                status: "draft".to_owned(),
                guard: "sandboxed".to_owned(),
                rules: "normal".to_owned(),
                fence: "open".to_owned(),
                checks_passed: None,
                counts_summary: "draft".to_owned(),
            });
        }
    }

    (rows, summary)
}

fn env_draft_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let err = is_tool_error(status, output);
    let (drafts, summary) = parse_env_draft(input, out_text.as_deref());

    let dismiss_key = format!("env-profile/draft-dismiss/{call_id}");
    let inspect_key = format!("env-profile/draft-inspect/{call_id}");
    let err_key = format!("env-profile/draft-err/{call_id}");
    let busy_key = format!("env-profile/draft-busy/{call_id}");

    let dismissed = s.ui.is_open(&dismiss_key);
    let inspect_open = s.ui.is_open(&inspect_key);
    let busy = s.ui.is_open(&busy_key);
    let rpc_err = s.ui.highlighted(&err_key);

    // Determine effective per-env approval & checkbox selection state
    let mut selected_names = Vec::new();
    let mut all_approved = !drafts.is_empty();
    for d in &drafts {
        let app_key = format!("env-profile/draft-approved/{call_id}/{}", d.name);
        let is_app = d.status == "approved" || s.ui.is_open(&app_key);
        if !is_app {
            all_approved = false;
            let unsel_key = format!("env-profile/draft-unsel/{call_id}/{}", d.name);
            if !s.ui.is_open(&unsel_key) {
                selected_names.push(d.name.clone());
            }
        }
    }

    let heading = if drafts.len() == 1 {
        format!("Draft environment: {}", drafts[0].name)
    } else if drafts.is_empty() {
        "Draft environment".to_owned()
    } else {
        format!("{} draft environments", drafts.len())
    };

    let status_pill = if err {
        pill_badge(
            "failed",
            t.status_danger_fg,
            t.status_danger_bg,
            t.status_danger_border,
            None,
        )
    } else if all_approved {
        pill_badge(
            "approved",
            t.status_success_fg,
            t.status_success_bg,
            t.status_success_border,
            Some(icons::check(10.0, t.status_success_fg)),
        )
    } else {
        pill_badge(
            "draft · awaiting approval",
            t.status_warning_fg,
            t.status_warning_bg,
            t.status_warning_border,
            None,
        )
    };

    let mut card = col()
        .key(format!("env-profile/draft/{call_id}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(icons::layers(15.0, t.fg_secondary))
                        .child(
                            text(heading)
                                .font(text_sm_medium())
                                .color(t.fg_primary)
                                .truncate()
                                .min_w(0.0),
                        ),
                )
                .child(status_pill),
        );

    if let Some(sum) = summary {
        if !sum.trim().is_empty() {
            card = card.child(
                text(sum)
                    .font(text_xs())
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            );
        }
    }

    if !drafts.is_empty() {
        let mut list = col()
            .w_full()
            .radius(8.0)
            .clip_soft(0.0)
            .fill(t.background)
            .border(1.0, t.border_subtle);

        for (idx, d) in drafts.iter().enumerate() {
            let app_key = format!("env-profile/draft-approved/{call_id}/{}", d.name);
            let unsel_key = format!("env-profile/draft-unsel/{call_id}/{}", d.name);
            let is_app = d.status == "approved" || s.ui.is_open(&app_key);
            let checked = !is_app && !s.ui.is_open(&unsel_key);

            if idx > 0 {
                list = list.child(el().w_full().h(1.0).fill(t.border_subtle));
            }

            let uk = unsel_key.clone();
            let ro = ctx.read_only;
            let checkbox = el()
                .key(format!("env-profile/draft-cb/{call_id}/{}", d.name))
                .w(16.0)
                .h(16.0)
                .radius(4.0)
                .center()
                .shrink()
                .fill(if is_app || checked {
                    t.primary
                } else {
                    t.background
                })
                .border(
                    1.0,
                    if is_app || checked {
                        t.primary
                    } else {
                        t.border_strong
                    },
                )
                .cursor(if is_app || ro {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                })
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if !is_app && !ro {
                        s.ui.toggle(uk.clone());
                        tx.instant();
                    }
                })
                .child(if is_app || checked {
                    icons::check(11.0, t.primary_foreground)
                } else {
                    el()
                });

            let mut badges = row().items_center().flex_wrap().gap(4.0);
            if let Some(gb) = env_guard_badge(&t, &d.guard) {
                badges = badges.child(gb);
            }
            badges = badges
                .child(env_rules_badge(&t, &d.rules))
                .child(env_fence_badge(&t, &d.fence))
                .child(env_checks_badge(&t, d.checks_passed))
                .child(env_status_badge(
                    &t,
                    if is_app { "approved" } else { &d.status },
                ));

            let row_el = row()
                .w_full()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(8.0)
                .px(12.0)
                .py(8.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(checkbox)
                        .child(env_color_dot(&t, &d.color))
                        .child(
                            col()
                                .gap(1.0)
                                .min_w(0.0)
                                .grow(1.0)
                                .child(
                                    row()
                                        .items_center()
                                        .gap(6.0)
                                        .child(
                                            text(d.title.clone())
                                                .font(text_xs_medium())
                                                .color(t.fg_primary)
                                                .truncate(),
                                        )
                                        .child(
                                            text(d.name.clone())
                                                .font(text_11_mono(400.0))
                                                .color(t.fg_tertiary)
                                                .truncate(),
                                        ),
                                )
                                .child(
                                    text(d.counts_summary.clone())
                                        .font(text_11(400.0))
                                        .color(t.fg_secondary)
                                        .truncate(),
                                ),
                        ),
                )
                .child(badges);

            list = list.child(row_el);
        }
        card = card.child(list);
    }

    if let Some(e) = rpc_err {
        card = card.child(
            text(e.to_owned())
                .font(text_xs())
                .color(t.status_danger_fg)
                .w_full()
                .wrap(),
        );
    }

    if inspect_open {
        card = card.child(inspect_drawer(&t, input, output));
    }

    // Footer actions
    let mut left_actions = row().items_center().flex_wrap().gap(6.0);
    if !all_approved && !err && !ctx.read_only {
        if !dismissed {
            let count = selected_names.len();
            let approve_label = if count <= 1 {
                "Approve".to_owned()
            } else {
                format!("Approve {count} environments")
            };
            let names_to_approve = selected_names.clone();
            let cid = call_id.to_owned();
            let bk = busy_key.clone();
            let ek = err_key.clone();

            left_actions = left_actions
                .child(
                    button_with(
                        cx,
                        vec![
                            icons::check(12.0, t.primary_foreground),
                            text(approve_label)
                                .font(text_xs_medium())
                                .color(t.primary_foreground),
                        ],
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                            .key(format!("env-profile/draft-approve/{call_id}"))
                            .has_svg(true)
                            .disabled(busy || count == 0),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.set_open(bk.clone(), true);
                        s.ui.clear_highlighted(&ek);
                        for env_name in names_to_approve.clone() {
                            let app_key = format!("env-profile/draft-approved/{cid}/{env_name}");
                            let bk2 = bk.clone();
                            let ek2 = ek.clone();
                            s.rpc.call::<methods::ApproveEnvironment>(
                                (env_name,),
                                move |s, res, tx| {
                                    s.ui.set_open(bk2, false);
                                    match res {
                                        Ok(_) => s.ui.set_open(app_key, true),
                                        Err(e) => s.ui.set_highlighted(ek2, e.to_string()),
                                    }
                                    tx.instant();
                                },
                            );
                        }
                        tx.instant();
                    }),
                )
                .child({
                    let dk = dismiss_key.clone();
                    button_with(
                        cx,
                        "Dismiss",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("env-profile/draft-dismiss-btn/{call_id}")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.set_open(dk.clone(), true);
                        tx.instant();
                    })
                });
        } else {
            let dk = dismiss_key.clone();
            left_actions = left_actions.child(
                button_with(
                    cx,
                    "Show actions",
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("env-profile/draft-show/{call_id}")),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.ui.set_open(dk.clone(), false);
                    tx.instant();
                }),
            );
        }
    }

    let ik = inspect_key.clone();
    left_actions = left_actions.child(
        button_with(
            cx,
            if inspect_open { "Hide raw" } else { "Inspect" },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("env-profile/draft-inspect-btn/{call_id}")),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(ik.clone());
            tx.instant();
        }),
    );

    card.child(
        row()
            .w_full()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(8.0)
            .child(left_actions)
            .child(
                text("agent: env_draft · human approval required")
                    .font(text_11(400.0))
                    .color(t.fg_tertiary),
            ),
    )
}

// ---------------------------------------------------------------------------
// 2. EnvLoginCard (`env_login`)
// ---------------------------------------------------------------------------

struct LoginReceipt {
    env: String,
    login: String,
    reason: Option<String>,
}

fn parse_env_login(input: &Value, output: Option<&str>) -> LoginReceipt {
    let mut env = input
        .get("env")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut login = input
        .get("login")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut reason = input
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_owned);

    if let Some(out) = output {
        if let Ok(val) = serde_json::from_str::<Value>(out.trim()) {
            if let Some(obj) = val.as_object() {
                if let Some(e) = obj.get("env").and_then(Value::as_str) {
                    if !e.is_empty() {
                        env = e.to_owned();
                    }
                }
                if let Some(l) = obj.get("login").and_then(Value::as_str) {
                    if !l.is_empty() {
                        login = l.to_owned();
                    }
                }
                if let Some(r) = obj.get("reason").and_then(Value::as_str) {
                    reason = Some(r.to_owned());
                }
            }
        }
    }
    LoginReceipt { env, login, reason }
}

fn env_login_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let err = is_tool_error(status, output);
    let receipt = parse_env_login(input, out_text.as_deref());

    let running_key = format!("env-profile/login-running/{call_id}");
    let outcome_key = format!("env-profile/login-outcome/{call_id}");
    let probe_key = format!("env-profile/login-probe/{call_id}");
    let err_key = format!("env-profile/login-err/{call_id}");
    let code_copied_key = format!("env-profile/login-copied/{call_id}");
    let inspect_key = format!("env-profile/login-inspect/{call_id}");

    let running = s.ui.is_open(&running_key) || status == ToolStatus::Running;
    let outcome: Option<types::LoginOutcome> = s
        .ui
        .highlighted(&outcome_key)
        .and_then(|raw| serde_json::from_str(raw).ok());
    let probed: Option<types::LoginState> = s
        .ui
        .highlighted(&probe_key)
        .and_then(|raw| serde_json::from_str(raw).ok());
    let run_err = s.ui.highlighted(&err_key);
    let inspect_open = s.ui.is_open(&inspect_key);

    let effective_state = if running {
        "running"
    } else if err || run_err.is_some() {
        "failed"
    } else if let Some(p) = &probed {
        match p.state {
            types::LoginStatus::Ok => "ok",
            types::LoginStatus::Expired => "expired",
            types::LoginStatus::Running => "running",
            types::LoginStatus::Unknown => "awaiting",
        }
    } else if let Some(o) = &outcome {
        match o.state {
            types::LoginStatus::Ok => "ok",
            types::LoginStatus::Expired => "expired",
            types::LoginStatus::Running => "running",
            types::LoginStatus::Unknown => "awaiting",
        }
    } else {
        "awaiting"
    };

    let status_badge = match effective_state {
        "ok" => pill_badge(
            "signed in",
            t.status_success_fg,
            t.status_success_bg,
            t.status_success_border,
            Some(icons::check(10.0, t.status_success_fg)),
        ),
        "running" => pill_badge(
            "signing in…",
            t.status_info_fg,
            t.status_info_bg,
            t.status_info_border,
            Some(icons::loader_2(10.0, t.status_info_fg)),
        ),
        "failed" => pill_badge(
            "failed",
            t.status_danger_fg,
            t.status_danger_bg,
            t.status_danger_border,
            None,
        ),
        "expired" => pill_badge(
            "sign-in required",
            t.share_amber,
            t.status_warning_bg,
            t.share_amber.alpha(0.6),
            None,
        ),
        _ => pill_badge(
            "awaiting sign-in",
            t.share_amber,
            t.status_warning_bg,
            t.share_amber.alpha(0.6),
            None,
        ),
    };

    let mut card = col()
        .key(format!("env-profile/login/{call_id}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(icons::key_round(15.0, t.fg_secondary))
                        .child(
                            text(format!("Sign in: {} · {}", receipt.env, receipt.login))
                                .font(text_sm_medium())
                                .color(t.fg_primary)
                                .truncate()
                                .min_w(0.0),
                        ),
                )
                .child(status_badge),
        );

    if let Some(reason) = &receipt.reason {
        if !reason.trim().is_empty() {
            card = card.child(
                text(reason.clone())
                    .font(text_xs())
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            );
        }
    }

    if let Some(p) = &probed {
        if !p.detail.trim().is_empty() {
            card = card.child(
                text(p.detail.clone())
                    .font(text_xs())
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            );
        }
    }

    // Remaining credential lifetime banner
    let expires_at = probed
        .as_ref()
        .and_then(|p| p.expires_at_ms)
        .or_else(|| outcome.as_ref().and_then(|o| o.expires_at_ms));
    if let Some(exp_ms) = expires_at {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let rem = format_login_remaining(exp_ms, now_ms);
        card = card.child(
            row()
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(6.0)
                .radius(8.0)
                .fill(t.status_success_bg)
                .border(1.0, t.status_success_border)
                .child(icons::clock(12.0, t.status_success_fg))
                .child(
                    text(format!("Credentials valid · {rem} remaining"))
                        .font(text_xs_medium())
                        .color(t.status_success_fg),
                ),
        );
    }

    // Device-code verification box
    if let Some(dev) = outcome.as_ref().and_then(|o| o.device.as_ref()) {
        let url_open = dev.url.clone();
        let code_copy = dev.code.clone();
        let ck = code_copied_key.clone();
        let copied = s.ui.is_open(&code_copied_key);

        card = card.child(
            col()
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(8.0)
                .radius(8.0)
                .fill(t.status_info_bg)
                .border(1.0, t.status_info_border)
                .child(
                    text("Enter this verification code in your browser:")
                        .font(text_xs_medium())
                        .color(t.status_info_fg),
                )
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(8.0)
                        .child(
                            el().px(10.0)
                                .py(5.0)
                                .radius(6.0)
                                .fill(t.background)
                                .border(1.0, t.border_subtle)
                                .child(
                                    text(dev.code.clone())
                                        .font(text_12_mono(600.0))
                                        .color(t.fg_primary)
                                        .selectable(true),
                                ),
                        )
                        .child(
                            row()
                                .items_center()
                                .gap(6.0)
                                .child(
                                    button_with(
                                        cx,
                                        vec![
                                            if copied {
                                                icons::check(12.0, t.status_success_fg)
                                            } else {
                                                icons::copy(12.0, t.foreground)
                                            },
                                            text(if copied { "Copied" } else { "Copy code" })
                                                .font(text_xs_medium())
                                                .color(if copied {
                                                    t.status_success_fg
                                                } else {
                                                    t.foreground
                                                }),
                                        ],
                                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                            .key(format!("env-profile/login-copy/{call_id}"))
                                            .has_svg(true),
                                    )
                                    .on_press(move |s: &mut State, tx: &mut Tx| {
                                        tx.copy(code_copy.clone());
                                        s.ui.set_open(ck.clone(), true);
                                        crate::session::schedule_copy_reset(s, ck.clone());
                                        tx.instant();
                                    }),
                                )
                                .child(
                                    button_with(
                                        cx,
                                        vec![
                                            icons::external_link(12.0, t.foreground),
                                            text("Open verification page")
                                                .font(text_xs_medium())
                                                .color(t.foreground),
                                        ],
                                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                            .key(format!("env-profile/login-dev-url/{call_id}"))
                                            .has_svg(true),
                                    )
                                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                                        let _ = tx.open_url(&url_open);
                                    }),
                                ),
                        ),
                ),
        );
    }

    // Interactive PTY indicator
    if let Some(term_id) = outcome.as_ref().and_then(|o| o.terminal_id.as_ref()) {
        let sid = ctx.session_id.to_owned();
        let tid = term_id.clone();
        let env_lbl = receipt.env.clone();
        card = card.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(10.0)
                .py(7.0)
                .radius(8.0)
                .fill(t.background)
                .border(1.0, t.border_subtle)
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .child(icons::terminal(13.0, t.fg_secondary))
                        .child(
                            text(format!("Interactive sign-in terminal: {term_id}"))
                                .font(text_11_mono(400.0))
                                .color(t.fg_primary),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        "Open terminal",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("env-profile/login-pty/{call_id}")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        let _ = crate::panes::open_tile(
                            s,
                            TileKind::Terminals,
                            sid.clone(),
                            Some(format!("terminal:{tid}")),
                            format!("Sign in · {env_lbl}"),
                            json!({ "id": tid }),
                            Some(DropEdge::Right),
                            tx,
                        );
                    }),
                ),
        );
    }

    // Output tail box
    if let Some(tail) = outcome
        .as_ref()
        .map(|o| o.output_tail.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        card = card.child(
            col()
                .w_full()
                .max_h(160.0)
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.background)
                .border(1.0, t.border_subtle)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(
                    text(tail.to_owned())
                        .font(text_11_mono(400.0))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap()
                        .selectable(true),
                ),
        );
    }

    if let Some(e) = run_err.or_else(|| if err { out_text.as_deref() } else { None }) {
        card = card.child(
            el().w_full()
                .px(10.0)
                .py(6.0)
                .radius(8.0)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(
                    text(e.to_owned())
                        .font(text_12_mono(400.0))
                        .color(t.status_danger_fg)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    if inspect_open {
        card = card.child(inspect_drawer(&t, input, output));
    }

    // Footer actions: Run login (`RunEnvironmentLogin`) + Check status (`CheckEnvironmentLogins`) + Inspect
    let mut actions = row().items_center().flex_wrap().gap(6.0);
    if !ctx.read_only && !receipt.env.is_empty() && !receipt.login.is_empty() {
        let env_run = receipt.env.clone();
        let login_run = receipt.login.clone();
        let sid = ctx.session_id.to_owned();
        let rk = running_key.clone();
        let ok = outcome_key.clone();
        let ek = err_key.clone();
        let run_label = if outcome.is_some() || effective_state == "failed" {
            "Retry sign in"
        } else {
            "Run login"
        };

        actions = actions.child(
            button_with(
                cx,
                vec![
                    icons::key_round(12.0, t.primary_foreground),
                    text(run_label)
                        .font(text_xs_medium())
                        .color(t.primary_foreground),
                ],
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                    .key(format!("env-profile/login-run/{call_id}"))
                    .has_svg(true)
                    .disabled(running),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.set_open(rk.clone(), true);
                s.ui.clear_highlighted(&ek);
                let rk2 = rk.clone();
                let ok2 = ok.clone();
                let ek2 = ek.clone();
                s.rpc.call::<methods::RunEnvironmentLogin>(
                    (env_run.clone(), login_run.clone(), Some(sid.clone())),
                    move |s, res, tx| {
                        s.ui.set_open(rk2, false);
                        match res {
                            Ok(out) => {
                                if let Ok(json_str) = serde_json::to_string(&out) {
                                    s.ui.set_highlighted(ok2, json_str);
                                }
                            }
                            Err(e) => {
                                s.ui.set_highlighted(ek2, e.to_string());
                            }
                        }
                        tx.instant();
                    },
                );
                tx.instant();
            }),
        );

        let env_check = receipt.env.clone();
        let login_match = receipt.login.clone();
        let pk = probe_key.clone();
        let ek_c = err_key.clone();
        actions = actions.child(
            button_with(
                cx,
                vec![
                    icons::refresh_cw(11.0, t.foreground),
                    text("Check status")
                        .font(text_xs_medium())
                        .color(t.foreground),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("env-profile/login-check/{call_id}"))
                    .has_svg(true)
                    .disabled(running),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.clear_highlighted(&ek_c);
                let pk2 = pk.clone();
                let ek2 = ek_c.clone();
                let lm = login_match.clone();
                s.rpc.call::<methods::CheckEnvironmentLogins>(
                    (env_check.clone(),),
                    move |s, res, tx| {
                        match res {
                            Ok(chk) => {
                                if let Some(hit) = chk
                                    .logins
                                    .iter()
                                    .find(|l| l.name == lm)
                                    .or_else(|| chk.logins.first())
                                {
                                    if let Ok(json_str) = serde_json::to_string(hit) {
                                        s.ui.set_highlighted(pk2, json_str);
                                    }
                                }
                            }
                            Err(e) => {
                                s.ui.set_highlighted(ek2, e.to_string());
                            }
                        }
                        tx.instant();
                    },
                );
                tx.instant();
            }),
        );
    }

    let ik = inspect_key.clone();
    actions = actions.child(
        button_with(
            cx,
            if inspect_open { "Hide raw" } else { "Inspect" },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("env-profile/login-inspect-btn/{call_id}")),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(ik.clone());
            tx.instant();
        }),
    );

    card.child(
        row()
            .w_full()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(8.0)
            .child(actions)
            .child(
                text("agent: env_login")
                    .font(text_11(400.0))
                    .color(t.fg_tertiary),
            ),
    )
}

// ---------------------------------------------------------------------------
// 3. EnvRequestCard & EnvRequestApproval (`env_request`)
// ---------------------------------------------------------------------------

struct EnvRequestReceipt {
    names: Vec<String>,
    reason: String,
    activated: Vec<String>,
    denied: Vec<String>,
}

fn parse_bracket_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_env_request(input: &Value, output: Option<&str>) -> EnvRequestReceipt {
    let mut names = Vec::new();
    let mut push_unique = |s: &str| {
        let tr = s.trim();
        if !tr.is_empty() && !names.iter().any(|x| x == tr) {
            names.push(tr.to_owned());
        }
    };
    if let Some(arr) = input.get("names").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str() {
                push_unique(s);
            }
        }
    }
    if let Some(s) = input.get("environment").and_then(Value::as_str) {
        push_unique(s);
    }
    if let Some(s) = input.get("name").and_then(Value::as_str) {
        push_unique(s);
    }
    let reason = input
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();

    let mut activated = Vec::new();
    let mut denied = Vec::new();
    if let Some(out) = output {
        let trimmed = out.trim();
        if trimmed.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if let Some(arr) = val.get("activated").and_then(Value::as_array) {
                    activated = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                }
                if let Some(arr) = val.get("denied").and_then(Value::as_array) {
                    denied = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                }
            }
        } else if let Some(a_idx) = trimmed.to_ascii_lowercase().find("activated:") {
            let after_a = &trimmed[a_idx..];
            if let (Some(l1), Some(r1)) = (after_a.find('['), after_a.find(']')) {
                if l1 < r1 {
                    activated = parse_bracket_list(&after_a[l1 + 1..r1]);
                }
                let after_first = &after_a[r1 + 1..];
                if let (Some(l2), Some(r2)) = (after_first.find('['), after_first.find(']')) {
                    if l2 < r2 {
                        denied = parse_bracket_list(&after_first[l2 + 1..r2]);
                    }
                }
            }
        }
    }

    if names.is_empty() {
        for n in activated.iter().chain(denied.iter()) {
            let tr = n.trim();
            if !tr.is_empty() && !names.iter().any(|x| x == tr) {
                names.push(tr.to_owned());
            }
        }
    }

    EnvRequestReceipt {
        names,
        reason,
        activated,
        denied,
    }
}

/// Port of `EnvRequestCard.tsx:EnvRequestApproval` — approval card before turning on environments.
pub fn env_request_approval(
    _s: &State,
    cx: &mut Cx<State>,
    key: &str,
    args: &Value,
    busy: bool,
    on_decide: impl Fn(&mut State, bool, &mut Tx) + Clone + 'static,
) -> El {
    let t = tok(cx);
    let rec = parse_env_request(args, None);
    let allow_label = if rec.names.len() == 1 {
        format!("Turn on {}", rec.names[0])
    } else if rec.names.is_empty() {
        "Turn on environment".to_owned()
    } else {
        format!("Turn on {} environments", rec.names.len())
    };
    let on_deny = on_decide.clone();
    let on_allow = on_decide;

    let mut card = col()
        .key(format!("env-profile/req-approval/{key}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_strong)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(icons::layers(15.0, t.fg_accent))
                .child(
                    text("Turn on environment for this chat?")
                        .font(text_sm_medium())
                        .color(t.fg_primary),
                ),
        );

    if !rec.reason.is_empty() {
        card = card.child(
            text(rec.reason)
                .font(text_xs())
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    if !rec.names.is_empty() {
        let mut chips = row().w_full().flex_wrap().gap(6.0);
        for n in &rec.names {
            chips = chips.child(
                row()
                    .items_center()
                    .gap(6.0)
                    .px(8.0)
                    .py(4.0)
                    .radius(8.0)
                    .fill(t.background)
                    .border(1.0, t.border_subtle)
                    .child(env_color_dot(&t, "neutral"))
                    .child(text(n.clone()).font(text_12_mono(500.0)).color(t.fg_primary)),
            );
        }
        card = card.child(chips);
    }

    card.child(
        row()
            .w_full()
            .items_center()
            .justify_end()
            .gap(8.0)
            .child(
                button_with(
                    cx,
                    "Not now",
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("env-profile/req-approval-deny/{key}"))
                        .disabled(busy),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    on_deny(s, false, tx);
                }),
            )
            .child(
                button_with(
                    cx,
                    allow_label,
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                        .key(format!("env-profile/req-approval-allow/{key}"))
                        .disabled(busy),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    on_allow(s, true, tx);
                }),
            ),
    )
}

fn env_request_card(
    s: &State,
    cx: &mut Cx<State>,
    _ctx: &CardCtx<'_>,
    call_id: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let rec = parse_env_request(input, out_text.as_deref());
    let inspect_key = format!("env-profile/req-inspect/{call_id}");
    let inspect_open = s.ui.is_open(&inspect_key);

    let (heading, pill) = if status == ToolStatus::Running {
        (
            "Requesting environment",
            pill_badge(
                "requesting",
                t.status_info_fg,
                t.status_info_bg,
                t.status_info_border,
                None,
            ),
        )
    } else if !rec.activated.is_empty() {
        (
            "Turned on",
            pill_badge(
                "on",
                t.status_success_fg,
                t.status_success_bg,
                t.status_success_border,
                Some(icons::check(10.0, t.status_success_fg)),
            ),
        )
    } else if !rec.denied.is_empty() || status == ToolStatus::Error {
        (
            "Not turned on",
            pill_badge(
                "not now",
                t.status_danger_fg,
                t.status_danger_bg,
                t.status_danger_border,
                Some(icons::x(10.0, t.status_danger_fg)),
            ),
        )
    } else {
        (
            "Environment request",
            pill_badge(
                "done",
                t.fg_secondary,
                t.bg_layer_2,
                t.border_subtle,
                None,
            ),
        )
    };

    let mut card = col()
        .key(format!("env-profile/req/{call_id}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .child(icons::layers(15.0, t.fg_secondary))
                        .child(text(heading).font(text_sm_medium()).color(t.fg_primary)),
                )
                .child(pill),
        );

    if !rec.reason.is_empty() {
        card = card.child(
            text(rec.reason)
                .font(text_xs())
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    if !rec.names.is_empty() {
        let mut rows_col = col().w_full().gap(6.0);
        for name in &rec.names {
            let is_on = rec.activated.iter().any(|a| a == name);
            let is_denied = rec.denied.iter().any(|d| d == name);
            let outcome_el = if is_on {
                pill_badge(
                    "✓ on",
                    t.status_success_fg,
                    t.status_success_bg,
                    t.status_success_border,
                    None,
                )
            } else if is_denied {
                pill_badge(
                    "✕ not now",
                    t.status_danger_fg,
                    t.status_danger_bg,
                    t.status_danger_border,
                    None,
                )
            } else {
                pill_badge(
                    "requested",
                    t.fg_secondary,
                    t.bg_layer_2,
                    t.border_subtle,
                    None,
                )
            };
            rows_col = rows_col.child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(10.0)
                    .py(6.0)
                    .radius(8.0)
                    .fill(t.background)
                    .border(1.0, t.border_subtle)
                    .child(
                        row()
                            .items_center()
                            .gap(8.0)
                            .child(env_color_dot(&t, "neutral"))
                            .child(
                                text(name.clone())
                                    .font(text_12_mono(500.0))
                                    .color(t.fg_primary),
                            ),
                    )
                    .child(outcome_el),
            );
        }
        card = card.child(rows_col);
    }

    if inspect_open {
        card = card.child(inspect_drawer(&t, input, output));
    }

    let ik = inspect_key.clone();
    card.child(
        row()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                button_with(
                    cx,
                    if inspect_open { "Hide raw" } else { "Inspect" },
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("env-profile/req-inspect-btn/{call_id}")),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.ui.toggle(ik.clone());
                    tx.instant();
                }),
            )
            .child(
                text("agent: env_request")
                    .font(text_11(400.0))
                    .color(t.fg_tertiary),
            ),
    )
}

// ---------------------------------------------------------------------------
// 4. AccessRequestCard (`env_request_access`)
// ---------------------------------------------------------------------------

struct AccessItem {
    kind: String,
    name: String,
    detail: String,
}

struct AccessRequestReceipt {
    request_id: String,
    status: String,
    env: String,
    items: Vec<AccessItem>,
    adds: Vec<Value>,
    widens: Vec<String>,
    reason: String,
    note: Option<String>,
    allow_prefix: Option<String>,
}

fn parse_access_items(val: Option<&Value>) -> Vec<AccessItem> {
    let Some(Value::Array(arr)) = val else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| {
            let obj = v.as_object()?;
            let kind = obj.get("kind").and_then(Value::as_str)?.trim().to_owned();
            let name = obj.get("name").and_then(Value::as_str)?.trim().to_owned();
            if kind.is_empty() || name.is_empty() {
                return None;
            }
            let detail = obj
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            Some(AccessItem { kind, name, detail })
        })
        .collect()
}

fn parse_access_request(input: &Value, output: Option<&str>) -> AccessRequestReceipt {
    let fallback_env = input
        .get("env")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let fallback_reason = input
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let fallback_items = parse_access_items(input.get("items"));
    let allow_prefix = input
        .get("allow_prefix")
        .or_else(|| input.get("command_prefix"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(out) = output {
        let trimmed = out.trim();
        if trimmed.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if let Some(obj) = val.as_object() {
                    let request_id = obj
                        .get("request_id")
                        .or_else(|| obj.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let status = obj
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("pending")
                        .to_owned();
                    let env = obj
                        .get("env")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or(fallback_env);
                    let items = parse_access_items(obj.get("items"));
                    let adds = obj
                        .get("adds")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let widens = obj
                        .get("widens")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    let reason = obj
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or(fallback_reason);
                    let note = obj
                        .get("note")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    return AccessRequestReceipt {
                        request_id,
                        status,
                        env,
                        items: if items.is_empty() { fallback_items } else { items },
                        adds,
                        widens,
                        reason,
                        note,
                        allow_prefix,
                    };
                }
            }
        }
    }

    AccessRequestReceipt {
        request_id: String::new(),
        status: "pending".to_owned(),
        env: fallback_env,
        items: fallback_items,
        adds: Vec::new(),
        widens: Vec::new(),
        reason: fallback_reason,
        note: None,
        allow_prefix,
    }
}

fn access_request_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    input: &Value,
    output: &Option<Value>,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let rec = parse_access_request(input, out_text.as_deref());

    let res_key = format!("env-profile/access-res/{call_id}");
    let err_key = format!("env-profile/access-err/{call_id}");
    let busy_key = format!("env-profile/access-busy/{call_id}");
    let note_open_key = format!("env-profile/access-note-open/{call_id}");
    let note_val_key = format!("env-profile/access-note-val/{call_id}");
    let allow_pat_key = format!("env-profile/access-allow-pat/{call_id}");
    let inspect_key = format!("env-profile/access-inspect/{call_id}");

    let effective_status = s
        .ui
        .highlighted(&res_key)
        .unwrap_or(rec.status.as_str());
    let busy = s.ui.is_open(&busy_key);
    let rpc_err = s.ui.highlighted(&err_key);
    let note_open = s.ui.is_open(&note_open_key);
    let selected_note = s.ui.highlighted(&note_val_key).map(str::to_owned);
    let active_allow_pat_id = s.ui.highlighted(&allow_pat_key).map(str::to_owned);
    let inspect_open = s.ui.is_open(&inspect_key);

    let status_badge = match effective_status {
        "added" => pill_badge(
            "added",
            t.status_success_fg,
            t.status_success_bg,
            t.status_success_border,
            Some(icons::check(10.0, t.status_success_fg)),
        ),
        "session" => pill_badge(
            "this session only",
            t.status_success_fg,
            t.status_success_bg,
            t.status_success_border,
            Some(icons::check(10.0, t.status_success_fg)),
        ),
        "denied" => pill_badge(
            "denied",
            t.status_danger_fg,
            t.status_danger_bg,
            t.status_danger_border,
            Some(icons::x(10.0, t.status_danger_fg)),
        ),
        _ => pill_badge(
            "awaiting decision",
            t.share_amber,
            t.status_warning_bg,
            t.share_amber.alpha(0.6),
            None,
        ),
    };

    let mut card = col()
        .key(format!("env-profile/access/{call_id}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(icons::shield(15.0, t.fg_accent))
                        .child(
                            text(if rec.env.is_empty() {
                                "Access request".to_owned()
                            } else {
                                format!("Access request: {}", rec.env)
                            })
                            .font(text_sm_medium())
                            .color(t.fg_primary)
                            .truncate()
                            .min_w(0.0),
                        ),
                )
                .child(status_badge),
        );

    if !rec.reason.is_empty() {
        card = card.child(
            text(rec.reason.clone())
                .font(text_xs())
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    // Requested items list
    if !rec.items.is_empty() {
        let mut items_col = col().w_full().gap(4.0);
        for item in &rec.items {
            items_col = items_col.child(
                row()
                    .w_full()
                    .items_center()
                    .flex_wrap()
                    .gap(6.0)
                    .px(10.0)
                    .py(6.0)
                    .radius(8.0)
                    .fill(t.background)
                    .border(1.0, t.border_subtle)
                    .child(pill_badge(
                        access_item_kind_label(&item.kind),
                        t.fg_secondary,
                        t.bg_layer_2,
                        t.border_subtle,
                        None,
                    ))
                    .child(
                        text(item.name.clone())
                            .font(text_12_mono(500.0))
                            .color(t.fg_primary),
                    )
                    .child(if !item.detail.is_empty() {
                        text(item.detail.clone())
                            .font(text_11(400.0))
                            .color(t.fg_tertiary)
                    } else {
                        el()
                    }),
            );
        }
        card = card.child(items_col);
    }

    // Widens chain warning banner
    if let Some(widens_line) = format_widens_line(&rec.env, &rec.widens) {
        let multi = rec.widens.len() > 1;
        card = card.child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(6.0)
                .radius(8.0)
                .fill(if multi {
                    t.status_warning_bg
                } else {
                    t.bg_layer_2.alpha(0.5)
                })
                .border(
                    1.0,
                    if multi {
                        t.status_warning_border
                    } else {
                        t.border_subtle
                    },
                )
                .child(icons::triangle_alert(
                    12.0,
                    if multi {
                        t.status_warning_fg
                    } else {
                        t.fg_secondary
                    },
                ))
                .child(
                    text(widens_line)
                        .font(text_xs())
                        .color(if multi {
                            t.status_warning_fg
                        } else {
                            t.fg_secondary
                        })
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    // Concrete primitives chips (metadata only, never values)
    if !rec.adds.is_empty() {
        let mut prim_row = row().w_full().flex_wrap().gap(4.0);
        for p in &rec.adds {
            if let Some(lbl) = format_primitive_summary(p) {
                prim_row = prim_row.child(
                    el().px(7.0)
                        .py(2.0)
                        .radius(6.0)
                        .fill(t.background)
                        .border(1.0, t.border_subtle)
                        .child(text(lbl).font(text_11_mono(400.0)).color(t.fg_secondary)),
                );
            }
        }
        card = card.child(prim_row);
    }

    // Optional command allow-pattern quick toggle (`AddEnvAllowPattern` / `RevokeEnvAllowPattern`)
    if let Some(prefix) = &rec.allow_prefix {
        if !ctx.read_only && !rec.env.is_empty() {
            let sid = ctx.session_id.to_owned();
            let env_n = rec.env.clone();
            let pref = prefix.clone();
            let apk = allow_pat_key.clone();
            let ek = err_key.clone();

            let btn = if let Some(pat_id) = active_allow_pat_id {
                button_with(
                    cx,
                    format!("Revoke allow `{prefix}`"),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("env-profile/access-revoke-pat/{call_id}")),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let apk2 = apk.clone();
                    let ek2 = ek.clone();
                    s.rpc.call::<methods::RevokeEnvAllowPattern>(
                        (sid.clone(), pat_id.clone()),
                        move |s, res, tx| {
                            match res {
                                Ok(_) => s.ui.clear_highlighted(&apk2),
                                Err(e) => s.ui.set_highlighted(ek2, e.to_string()),
                            }
                            tx.instant();
                        },
                    );
                    tx.instant();
                })
            } else {
                button_with(
                    cx,
                    format!("Allow `{prefix}` in {} for 1h", rec.env),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("env-profile/access-add-pat/{call_id}")),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let apk2 = apk.clone();
                    let ek2 = ek.clone();
                    s.rpc.call::<methods::AddEnvAllowPattern>(
                        (sid.clone(), env_n.clone(), pref.clone(), 3600),
                        move |s, res, tx| {
                            match res {
                                Ok(added) => s.ui.set_highlighted(apk2, added.id),
                                Err(e) => s.ui.set_highlighted(ek2, e.to_string()),
                            }
                            tx.instant();
                        },
                    );
                    tx.instant();
                })
            };
            card = card.child(row().items_center().gap(6.0).child(btn));
        }
    }

    // Optional free-text deny-note input (when `+ note` toggled)
    if note_open && effective_status == "pending" && !ctx.read_only {
        let note_edit = s
            .session
            .editors
            .access_notes
            .get(call_id)
            .unwrap_or(&s.session.editors.empty_edit);
        let cid_edit = call_id.to_owned();
        let cid_change = call_id.to_owned();
        let nvk = note_val_key.clone();
        let note_field = rune::text_input(note_edit, text_xs())
            .key(format!("env-profile/access-note-input/{call_id}"))
            .label("Optional note for the agent")
            .placeholder("Optional note for the agent…", t.fg_tertiary)
            .single_line()
            .align_y(rune::Align::Center)
            .autofocus()
            .h(28.0)
            .min_w(160.0)
            .grow(1.0)
            .px(8.0)
            .radius(6.0)
            .fill(t.background)
            .border(1.0, t.border_subtle)
            .color(t.fg_primary)
            .caret(t.fg_primary, t.fg_accent.alpha(0.25))
            .on_edit(move |st: &mut State| {
                st.session
                    .editors
                    .access_notes
                    .entry(cid_edit.clone())
                    .or_default()
            })
            .on_input_change(move |st: &mut State, _tx: &mut Tx| {
                let val = st
                    .session
                    .editors
                    .access_notes
                    .get(&cid_change)
                    .map(|te| te.text.trim().to_owned())
                    .unwrap_or_default();
                if val.is_empty() {
                    st.ui.clear_highlighted(&nvk);
                } else {
                    st.ui.set_highlighted(nvk.clone(), val);
                }
            });
        card = card.child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .child(
                    text("Note:")
                        .font(text_11(500.0))
                        .color(t.fg_secondary),
                )
                .child(note_field),
        );
    }

    // Resolution note banner
    if let Some(note) = &rec.note {
        if !note.trim().is_empty() {
            card = card.child(
                text(format!("Note: {note}"))
                    .font(text_xs())
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            );
        }
    }

    if let Some(e) = rpc_err {
        card = card.child(
            text(e.to_owned())
                .font(text_xs())
                .color(t.status_danger_fg)
                .w_full()
                .wrap(),
        );
    }

    if inspect_open {
        card = card.child(inspect_drawer(&t, input, output));
    }

    // Footer actions
    let mut actions = row().items_center().flex_wrap().gap(6.0);
    if effective_status == "pending" && !ctx.read_only {
        let req_id = if rec.request_id.is_empty() {
            call_id.to_owned()
        } else {
            rec.request_id.clone()
        };

        let make_resolve = |decision: types::AccessRequestDecision,
                            status_str: &'static str,
                            note: Option<String>| {
            let rid = req_id.clone();
            let rk = res_key.clone();
            let bk = busy_key.clone();
            let ek = err_key.clone();
            move |s: &mut State, tx: &mut Tx| {
                s.ui.set_open(bk.clone(), true);
                s.ui.clear_highlighted(&ek);
                let rk2 = rk.clone();
                let bk2 = bk.clone();
                let ek2 = ek.clone();
                s.rpc.call::<methods::ResolveAccessRequest>(
                    (rid.clone(), decision, note.clone()),
                    move |s, res, tx| {
                        s.ui.set_open(bk2, false);
                        match res {
                            Ok(_) => s.ui.set_highlighted(rk2, status_str),
                            Err(e) => s.ui.set_highlighted(ek2, e.to_string()),
                        }
                        tx.instant();
                    },
                );
                tx.instant();
            }
        };

        let add_label = if rec.env.is_empty() {
            "Add to env".to_owned()
        } else {
            format!("Add to {}", rec.env)
        };

        actions = actions
            .child(
                button_with(
                    cx,
                    add_label,
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                        .key(format!("env-profile/access-add/{call_id}"))
                        .disabled(busy),
                )
                .on_press(make_resolve(types::AccessRequestDecision::Add, "added", None)),
            )
            .child(
                button_with(
                    cx,
                    "This session only",
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("env-profile/access-session/{call_id}"))
                        .disabled(busy),
                )
                .on_press(make_resolve(
                    types::AccessRequestDecision::Session,
                    "session",
                    None,
                )),
            )
            .child(
                button_with(
                    cx,
                    "Deny",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("env-profile/access-deny/{call_id}"))
                        .disabled(busy),
                )
                .on_press(make_resolve(
                    types::AccessRequestDecision::Deny,
                    "denied",
                    selected_note.clone(),
                )),
            )
            .child({
                let nok = note_open_key.clone();
                button_with(
                    cx,
                    if note_open { "Hide note" } else { "+ note" },
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("env-profile/access-note-btn/{call_id}")),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.ui.toggle(nok.clone());
                    tx.instant();
                })
            });
    }

    let ik = inspect_key.clone();
    actions = actions.child(
        button_with(
            cx,
            if inspect_open { "Hide raw" } else { "Inspect" },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("env-profile/access-inspect-btn/{call_id}")),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(ik.clone());
            tx.instant();
        }),
    );

    card.child(
        row()
            .w_full()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(8.0)
            .child(actions)
            .child(
                text("agent: env_request_access")
                    .font(text_11(400.0))
                    .color(t.fg_tertiary),
            ),
    )
}

// ---------------------------------------------------------------------------
// 5. ProfileDraftCard (`profile_draft`)
// ---------------------------------------------------------------------------

struct ParsedProfileDraft {
    draft_id: Option<String>,
    name: String,
    description: Option<String>,
    groups: Vec<(String, String)>,
    skills: Vec<String>,
    mcp: Vec<String>,
    tools: Vec<String>,
    assign_to: Option<String>,
    exists: bool,
    builtin_clash: bool,
    token_size: Option<u64>,
    everything_token_size: Option<u64>,
}

fn parse_string_array(val: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(arr)) = val else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_groups_map(val: Option<&Value>) -> Vec<(String, String)> {
    let Some(Value::Object(map)) = val else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (k, v) in map {
        if let Some(st) = v.as_str() {
            if matches!(st, "included" | "on_request" | "off") {
                let clean = k.trim().strip_prefix("cat:").unwrap_or(k.trim()).to_owned();
                if !clean.is_empty() {
                    out.push((clean, st.to_owned()));
                }
            }
        }
    }
    out
}

fn parse_profile_draft(input: &Value, output: Option<&str>) -> ParsedProfileDraft {
    let arg_name = input
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let arg_desc = input
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let arg_groups = parse_groups_map(input.get("groups"));
    let arg_skills = parse_string_array(input.get("skills"));
    let arg_mcp = parse_string_array(input.get("mcp"));
    let arg_tools = parse_string_array(input.get("tools"));
    let arg_assign = input
        .get("assign_to")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(out) = output {
        let trimmed = out.trim();
        if trimmed.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if let Some(obj) = val.as_object() {
                    let draft_id = obj
                        .get("draft_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let name = obj
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or(arg_name);
                    let groups = parse_groups_map(obj.get("groups"));
                    let skills = parse_string_array(obj.get("skills"));
                    let mcp = parse_string_array(obj.get("mcp"));
                    let tools = parse_string_array(obj.get("tools"));
                    return ParsedProfileDraft {
                        draft_id,
                        name,
                        description: obj
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or(arg_desc),
                        groups: if groups.is_empty() { arg_groups } else { groups },
                        skills: if skills.is_empty() { arg_skills } else { skills },
                        mcp: if mcp.is_empty() { arg_mcp } else { mcp },
                        tools: if tools.is_empty() { arg_tools } else { tools },
                        assign_to: obj
                            .get("assign_to")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or(arg_assign),
                        exists: obj.get("exists").and_then(Value::as_bool).unwrap_or(false),
                        builtin_clash: obj
                            .get("builtin_clash")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        token_size: obj.get("token_size").and_then(Value::as_u64),
                        everything_token_size: obj
                            .get("everything_token_size")
                            .and_then(Value::as_u64),
                    };
                }
            }
        }

        // Parse engine text receipt:
        // "drafted profile `<name>` (pd-...) ... measured <N> tokens vs <M> for Everything"
        let mut draft_id = None;
        let mut name = arg_name.clone();
        if let Some(idx) = trimmed.find("drafted profile `") {
            let after = &trimmed[idx + "drafted profile `".len()..];
            if let Some(end_tick) = after.find('`') {
                name = after[..end_tick].to_owned();
                let after_name = &after[end_tick + 1..];
                if let Some(lp) = after_name.find("(pd-") {
                    if let Some(rp) = after_name[lp + 1..].find(')') {
                        draft_id = Some(after_name[lp + 1..lp + 1 + rp].to_owned());
                    }
                }
            }
        }
        let mut assign_to = arg_assign.clone();
        if let Some(idx) = trimmed.find("assign_to `") {
            let after = &trimmed[idx + "assign_to `".len()..];
            if let Some(end_tick) = after.find('`') {
                assign_to = Some(after[..end_tick].to_owned());
            }
        }
        let mut token_size = None;
        let mut everything_token_size = None;
        if let Some(idx) = trimmed.find("measured ") {
            let after = &trimmed[idx + "measured ".len()..];
            let toks: Vec<&str> = after.split_whitespace().collect();
            if toks.len() >= 5 && toks[1] == "tokens" && toks[2] == "vs" {
                token_size = toks[0].parse::<u64>().ok();
                everything_token_size = toks[3].parse::<u64>().ok();
            }
        }
        return ParsedProfileDraft {
            draft_id,
            name,
            description: arg_desc,
            groups: arg_groups,
            skills: arg_skills,
            mcp: arg_mcp,
            tools: arg_tools,
            assign_to,
            exists: trimmed.contains("(exists:"),
            builtin_clash: trimmed.contains("(built-in name:"),
            token_size,
            everything_token_size,
        };
    }

    ParsedProfileDraft {
        draft_id: None,
        name: arg_name,
        description: arg_desc,
        groups: arg_groups,
        skills: arg_skills,
        mcp: arg_mcp,
        tools: arg_tools,
        assign_to: arg_assign,
        exists: false,
        builtin_clash: false,
        token_size: None,
        everything_token_size: None,
    }
}

fn chip_section(t: &Tok, title: &str, items: Vec<El>) -> El {
    let mut wrap_row = row().w_full().flex_wrap().gap(4.0);
    for it in items {
        wrap_row = wrap_row.child(it);
    }
    col()
        .w_full()
        .gap(4.0)
        .child(text(title).font(text_11(500.0)).color(t.fg_secondary))
        .child(wrap_row)
}

fn profile_draft_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let err = is_tool_error(status, output);
    let draft = parse_profile_draft(input, out_text.as_deref());

    let outcome_key = format!("env-profile/profile-outcome/{call_id}");
    let err_key = format!("env-profile/profile-err/{call_id}");
    let busy_key = format!("env-profile/profile-busy/{call_id}");

    let outcome = s.ui.highlighted(&outcome_key);
    let rpc_err = s.ui.highlighted(&err_key);
    let busy = s.ui.is_open(&busy_key);

    let status_pill = if err {
        pill_badge(
            "failed",
            t.status_danger_fg,
            t.status_danger_bg,
            t.status_danger_border,
            None,
        )
    } else if let Some(out) = outcome {
        if out.starts_with("Discarded") {
            pill_badge(
                "discarded",
                t.fg_secondary,
                t.bg_layer_2,
                t.border_subtle,
                None,
            )
        } else {
            pill_badge(
                "saved",
                t.status_success_fg,
                t.status_success_bg,
                t.status_success_border,
                Some(icons::check(10.0, t.status_success_fg)),
            )
        }
    } else if status == ToolStatus::Running {
        pill_badge(
            "drafting…",
            t.status_info_fg,
            t.status_info_bg,
            t.status_info_border,
            None,
        )
    } else {
        pill_badge(
            "awaiting decision",
            t.share_amber,
            t.status_warning_bg,
            t.share_amber.alpha(0.6),
            None,
        )
    };

    let mut header_left = row()
        .items_center()
        .flex_wrap()
        .gap(6.0)
        .min_w(0.0)
        .grow(1.0)
        .child(icons::bot(15.0, t.fg_accent))
        .child(
            text("Profile draft")
                .font(text_sm_medium())
                .color(t.fg_primary),
        );
    if !draft.name.is_empty() {
        header_left = header_left.child(
            el().px(6.0)
                .py(2.0)
                .radius(6.0)
                .fill(t.background)
                .border(1.0, t.border_subtle)
                .child(
                    text(draft.name.clone())
                        .font(text_11_mono(500.0))
                        .color(t.fg_primary),
                ),
        );
    }
    if let Some(agent) = &draft.assign_to {
        header_left = header_left.child(pill_badge(
            format!("For {agent}"),
            t.status_info_fg,
            t.status_info_bg,
            t.status_info_border,
            None,
        ));
    }

    let mut card = col()
        .key(format!("env-profile/profile/{call_id}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(header_left)
                .child(status_pill),
        );

    if let Some(desc) = &draft.description {
        card = card.child(
            text(desc.clone())
                .font(text_xs())
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    // Measured prompt size bar (`formatTokens(tokenSize) vs formatTokens(everythingTokenSize) Everything`)
    if let Some(tok_sz) = draft.token_size {
        let ratio = draft
            .everything_token_size
            .filter(|&all| all > 0)
            .map(|all| (tok_sz as f32 / all as f32).clamp(0.04, 1.0))
            .unwrap_or(0.5);
        let size_label = match draft.everything_token_size {
            Some(all) if all > 0 => {
                let pct = ((tok_sz as f64 / all as f64) * 100.0).round() as u64;
                format!(
                    "{} vs {} Everything ({pct}%)",
                    format_tokens(tok_sz),
                    format_tokens(all)
                )
            }
            _ => format_tokens(tok_sz),
        };
        card = card.child(
            col()
                .w_full()
                .gap(4.0)
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.background)
                .border(1.0, t.border_subtle)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            text("Measured prompt size")
                                .font(text_11(500.0))
                                .color(t.fg_secondary),
                        )
                        .child(
                            text(size_label)
                                .font(text_11_mono(500.0))
                                .color(t.fg_primary),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .h(6.0)
                        .radius(3.0)
                        .clip_soft(0.0)
                        .fill(t.bg_layer_2)
                        .child(
                            el().grow(ratio)
                                .h(6.0)
                                .radius(3.0)
                                .fill(t.fg_accent),
                        )
                        .child(el().grow((1.0 - ratio).max(0.0)).h(6.0)),
                ),
        );
    }

    // Groups, Skills, MCP servers, Single tools chip rows
    if !draft.groups.is_empty() {
        let chips: Vec<El> = draft
            .groups
            .iter()
            .map(|(gid, st)| {
                let (fg, bg, border) = match st.as_str() {
                    "included" => (
                        t.status_success_fg,
                        t.status_success_bg,
                        t.status_success_border,
                    ),
                    "on_request" => (
                        t.status_info_fg,
                        t.status_info_bg,
                        t.status_info_border,
                    ),
                    _ => (t.fg_tertiary, t.bg_layer_2, t.border_subtle),
                };
                pill_badge(
                    format!("{} · {}", group_label(gid), group_state_label(st)),
                    fg,
                    bg,
                    border,
                    None,
                )
            })
            .collect();
        card = card.child(chip_section(&t, "Groups", chips));
    }

    if !draft.skills.is_empty() {
        let chips: Vec<El> = draft
            .skills
            .iter()
            .map(|sk| pill_badge(sk.clone(), t.fg_primary, t.background, t.border_subtle, None))
            .collect();
        card = card.child(chip_section(&t, "Skills", chips));
    }

    if !draft.mcp.is_empty() {
        let chips: Vec<El> = draft
            .mcp
            .iter()
            .map(|m| {
                el().px(7.0)
                    .py(2.0)
                    .radius(6.0)
                    .fill(t.background)
                    .border(1.0, t.border_subtle)
                    .child(text(m.clone()).font(text_11_mono(400.0)).color(t.fg_primary))
            })
            .collect();
        card = card.child(chip_section(&t, "MCP servers", chips));
    }

    if !draft.tools.is_empty() {
        let chips: Vec<El> = draft
            .tools
            .iter()
            .map(|tl| {
                el().px(7.0)
                    .py(2.0)
                    .radius(6.0)
                    .fill(t.background)
                    .border(1.0, t.border_subtle)
                    .child(text(tl.clone()).font(text_11_mono(400.0)).color(t.fg_secondary))
            })
            .collect();
        card = card.child(chip_section(&t, "Single tools", chips));
    }

    // Name clash advisory
    if draft.builtin_clash || draft.exists {
        let msg = if draft.builtin_clash {
            format!(
                "`{}` is a built-in profile name — choose Edit to rename before saving.",
                draft.name
            )
        } else {
            format!(
                "A profile named `{}` already exists — saving will overwrite it.",
                draft.name
            )
        };
        card = card.child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(6.0)
                .radius(8.0)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::triangle_alert(13.0, t.status_warning_fg))
                .child(
                    text(msg)
                        .font(text_xs())
                        .color(t.status_warning_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    if let Some(e) = rpc_err.or_else(|| if err { out_text.as_deref() } else { None }) {
        card = card.child(
            el().w_full()
                .px(10.0)
                .py(6.0)
                .radius(8.0)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(
                    text(e.to_owned())
                        .font(text_xs())
                        .color(t.status_danger_fg)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    // Outcome line or decision buttons (`ProfileDraftDecide`)
    if let Some(out_lbl) = outcome {
        card = card.child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::check(13.0, t.status_success_fg))
                .child(
                    text(out_lbl.to_owned())
                        .font(text_xs_medium())
                        .color(t.status_success_fg),
                ),
        );
    } else if !err && !ctx.read_only {
        let did = draft
            .draft_id
            .clone()
            .unwrap_or_else(|| call_id.to_owned());

        let make_decide = |choice: types::ProfileDraftChoice, assign: Option<String>| {
            let draft_id = did.clone();
            let ok = outcome_key.clone();
            let bk = busy_key.clone();
            let ek = err_key.clone();
            move |s: &mut State, tx: &mut Tx| {
                s.ui.set_open(bk.clone(), true);
                s.ui.clear_highlighted(&ek);
                let ok2 = ok.clone();
                let bk2 = bk.clone();
                let ek2 = ek.clone();
                s.rpc.call::<methods::ProfileDraftDecide>(
                    (draft_id.clone(), choice, assign.clone(), None),
                    move |s, res, tx| {
                        s.ui.set_open(bk2, false);
                        match res {
                            Ok(reply) => {
                                let label = match reply.choice {
                                    types::ProfileDraftChoice::Discard => "Discarded".to_owned(),
                                    types::ProfileDraftChoice::SaveAndAssign => {
                                        if let Some(ag) = reply.assigned_to {
                                            format!("Saved and assigned to {ag}")
                                        } else {
                                            "Saved".to_owned()
                                        }
                                    }
                                    types::ProfileDraftChoice::Save => "Saved".to_owned(),
                                };
                                s.ui.set_highlighted(ok2, label);
                            }
                            Err(e) => {
                                s.ui.set_highlighted(ek2, e.to_string());
                            }
                        }
                        tx.instant();
                    },
                );
                tx.instant();
            }
        };

        let mut actions = row().w_full().items_center().flex_wrap().gap(6.0);
        if let Some(agent) = &draft.assign_to {
            actions = actions.child(
                button_with(
                    cx,
                    format!("Save and assign to {agent}"),
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                        .key(format!("env-profile/profile-save-assign/{call_id}"))
                        .disabled(busy || draft.builtin_clash),
                )
                .on_press(make_decide(
                    types::ProfileDraftChoice::SaveAndAssign,
                    Some(agent.clone()),
                )),
            );
        }

        actions = actions.child(
            button_with(
                cx,
                "Save",
                ButtonProps::new(
                    if draft.assign_to.is_some() {
                        ButtonVariant::Outline
                    } else {
                        ButtonVariant::Default
                    },
                    ButtonSize::Xs,
                )
                .key(format!("env-profile/profile-save/{call_id}"))
                .disabled(busy || draft.builtin_clash),
            )
            .on_press(make_decide(types::ProfileDraftChoice::Save, None)),
        );

        // Edit opens Settings › Profiles pane prefilled with this draft
        {
            let sid = ctx.session_id.to_owned();
            let draft_id_edit = did.clone();
            let draft_name_edit = draft.name.clone();
            let assign_edit = draft.assign_to.clone();
            actions = actions.child(
                button_with(
                    cx,
                    vec![
                        icons::pencil(11.0, t.foreground),
                        text("Edit").font(text_xs_medium()).color(t.foreground),
                    ],
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("env-profile/profile-edit/{call_id}"))
                        .has_svg(true)
                        .disabled(busy),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let _ = crate::panes::open_tile(
                        s,
                        TileKind::Settings,
                        sid.clone(),
                        Some("settings:profiles".to_owned()),
                        "Settings · Profiles".to_owned(),
                        json!({
                            "section": "profiles",
                            "draftId": draft_id_edit,
                            "name": draft_name_edit,
                            "assignTo": assign_edit,
                        }),
                        Some(DropEdge::Right),
                        tx,
                    );
                }),
            );
        }

        actions = actions.child(
            button_with(
                cx,
                "Discard",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("env-profile/profile-discard/{call_id}"))
                    .disabled(busy),
            )
            .on_press(make_decide(types::ProfileDraftChoice::Discard, None)),
        );

        card = card.child(actions);
    }

    card
}

// ---------------------------------------------------------------------------
// Public frozen seam: `env_profile_cards::view`
// ---------------------------------------------------------------------------

/// Dispatches environment and profile draft cards (`env_draft`, `env_login`, `env_request`,
/// `env_request_access`, `profile_draft`) matching `MessageTool.tsx`.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::Tool {
        call_id,
        name,
        input,
        output,
        status,
        ..
    } = &entry.kind
    else {
        return el().key(format!("env-profile/empty/{}", entry.id));
    };

    match name.as_str() {
        "env_draft" => env_draft_card(s, cx, ctx, call_id, input, output, *status),
        "env_login" => env_login_card(s, cx, ctx, call_id, input, output, *status),
        "env_request" | "env.activate" => {
            env_request_card(s, cx, ctx, call_id, input, output, *status)
        }
        "env_request_access" => access_request_card(s, cx, ctx, call_id, input, output),
        "profile_draft" => profile_draft_card(s, cx, ctx, call_id, input, output, *status),
        _ => el().key(format!("env-profile/unknown/{call_id}")),
    }
}
