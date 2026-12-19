//! Single indented subagent row (`SubagentRow` in `components/sidebar/AgentTree.tsx`).
//!
//! Renders `8 + depth * 12` pt indent with a subtle `1px` vertical tree guide line, live status /
//! harness indicator (`ThinkingIndicator`, `HarnessGlyph`, `WatchDot` + `EyeMark`, or stream
//! `GitFork`), truncated peer name, optional stream tag, observed source badge (`ACP` /
//! `opencode` / `omp task`), tool-cap badge, `cost_short` / watch cost cell, running jobs/PTYs
//! counts, short model label, machine chip, compact relative age (`ago`), and hover-revealed
//! `SidebarPopoutButton`.
//!
//! Owned by the `sidebar-tree` lane.

use rune::{Color, Cursor, El, TextStyle, Tx, col, el, row, text};

use crate::app::{Route, State, navigate};
use crate::composer_meta::model_label::model_labels;
use crate::composer_meta::money::{ago, cost_short, cost_title, format_cents};
use crate::icons;
use crate::new_chat::pickers::harness_glyph::{HarnessKey, harness_glyph, harness_key};
use crate::sidebar::agent_tree::{
    age_short, ago_from, effective_now_ms, is_live, is_stream, observed_cost, parse_iso_ms,
};
use crate::sidebar::chrome::sidebar_popout_button;
use crate::sidebar::indicators::{pulse_dot, thinking_indicator};
use crate::sidebar::session_tree::{open_target, row_machine_name};
use crate::theme::{Tok, font, text_px, text_xs_mono, weight};
use crate::wire::types::{
    AgentInfo, AgentState, CostBucket, CostRule, Money, ObservedMeta, ObservedSource,
    ObservedState, Risk, SessionActivity, SessionActivityState,
};

/// Render one indented `SubagentRow` (`h-7` = 28 pt) inside `AgentTree`.
///
/// Called inside `El::virtual_rows` (receives `Tok` + `dark`, no `Cx`).
pub fn subagent_row(
    s: &State,
    t: Tok,
    _dark: bool,
    agent: &AgentInfo,
    cost: Option<&CostBucket>,
    depth: usize,
) -> El {
    let sessions = &s.sidebar.store.sessions;
    let opens = if s.sidebar.store.index.len() == sessions.len() {
        s.sidebar.store.index.open_target(&agent.id).to_owned()
    } else {
        open_target(&agent.id, sessions).to_owned()
    };
    let active = matches!(&s.route, Route::Session(cur) if cur == &agent.id || cur == &opens);

    let observed = agent.observed.as_ref();
    let resting = observed.is_some_and(|o| {
        matches!(
            o.state,
            ObservedState::Idle | ObservedState::Pending | ObservedState::Unknown
        )
    });
    let stream = is_stream(agent.kind);
    let stream_accent = stream.then(|| stream_color(t, &agent.name));
    let stream_running = stream && is_live(&agent.state);
    let stream_done = stream && !stream_running;

    let pad_left = 8.0 + (depth as f32) * 12.0;
    let text_color = if active {
        t.foreground
    } else {
        t.fg_secondary
    };
    let row_weight = if active {
        weight::MEDIUM
    } else {
        weight::NORMAL
    };
    let xs_num = TextStyle::new(12.0, weight::NORMAL)
        .lh(16.0)
        .family(font::SANS)
        .features("'tnum' 1");

    let display_name = if agent.name.is_empty() {
        "Subagent"
    } else {
        agent.name.as_str()
    };

    let row_title = if let Some(obs) = observed {
        format!(
            "{} · watching · {} · {}",
            display_name,
            observed_label(obs.state),
            model_label_full(agent)
        )
    } else if stream {
        format!("{} · stream · {}", display_name, state_word(&agent.state))
    } else {
        state_word(&agent.state)
    };

    let mut content = row()
        .key(format!("sidebar/sub/{}", agent.id))
        .role("button")
        .label(display_name.to_owned())
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .pl(pad_left)
        .pr(8.0)
        .gap(6.0)
        .items_center()
        .radius(8.0)
        .clip_x()
        .fill(if active {
            t.sidebar_accent
        } else {
            Color::TRANSPARENT
        })
        .group_fill(t.sidebar_accent)
        .press_fill(t.sidebar_accent)
        .help(row_title);

    if resting {
        content = content.opacity(0.60);
    } else if stream_done {
        content = content.opacity(0.65);
    }

    let opens_for_press = opens.clone();
    content = content.on_press(move |s: &mut State, tx: &mut Tx| {
        navigate(s, Route::Session(opens_for_press.clone()), tx);
    });

    // Leading status / harness / stream / watch-only indicator(s).
    if let Some(obs) = observed {
        content = content
            .child(watch_dot(t, obs.state, text_color))
            .child(icons::eye(12.0, text_color).opacity(0.70));
    } else if let Some(accent) = stream_accent {
        let tip = format!(
            "{} · stream · {}",
            display_name,
            if agent.model.is_empty() {
                "model unknown"
            } else {
                agent.model.as_str()
            }
        );
        content = content.child(
            el().w(16.0)
                .h(16.0)
                .center()
                .help(tip)
                .child(icons::git_fork(14.0, accent)),
        );
    } else {
        let tone = state_tone(t, agent);
        let is_theuth = harness_key(agent.agent.as_deref()) == HarnessKey::Theuth;
        let glyph = if matches!(agent.state, AgentState::Running) && is_theuth {
            thinking_indicator(14.0, tone)
        } else {
            harness_glyph(agent.agent.as_deref(), 14.0, tone)
        };
        let tip = format!(
            "{} · {}",
            agent
                .agent
                .as_deref()
                .filter(|a| !a.is_empty())
                .unwrap_or("theuth"),
            if agent.model.is_empty() {
                "model unknown"
            } else {
                agent.model.as_str()
            }
        );
        content = content.child(el().w(16.0).h(16.0).center().help(tip).child(glyph));
    }

    // Truncated agent name (`grow(1.0).shrink_by(1.0).min_w(60.0).truncate()`):
    // holds readable width while trailing model/machine badges yield with higher `shrink_by` weights.
    let name_el = if stream {
        text(display_name.to_owned())
            .font(text_xs_mono(weight::SEMIBOLD))
            .color(if stream_running || active {
                t.foreground
            } else {
                t.fg_secondary
            })
            .grow(1.0)
            .shrink_by(1.0)
            .min_w(60.0)
            .truncate()
            .help_when_truncated(display_name.to_owned())
    } else {
        text(display_name.to_owned())
            .font(text_px(12.0, 16.0, row_weight))
            .color(text_color)
            .grow(1.0)
            .shrink_by(1.0)
            .min_w(60.0)
            .truncate()
            .help_when_truncated(display_name.to_owned())
    };
    content = content.child(name_el);

    // Compact trailing tags (in Rune, elements default to flex-shrink: 0).
    if let Some(accent) = stream_accent {
        let tag_fg = if stream_running {
            accent
        } else {
            t.fg_tertiary
        };
        let tag_border = if stream_running {
            accent.alpha(0.40)
        } else {
            t.border_subtle
        };
        content = content.child(
            el().px(4.0).radius(4.0).border(1.0, tag_border).child(
                text("STREAM")
                    .font(text_px(9.5, 14.0, weight::MEDIUM).tracking(0.24))
                    .color(tag_fg),
            ),
        );
    }

    if let Some(obs) = observed {
        content = content.child(
            el().px(4.0)
                .radius(4.0)
                .border(1.0, t.border_subtle)
                .child(
                    text(source_tag(obs.source))
                        .font(text_px(10.0, 16.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    }

    if let Some(cap) = agent.cap {
        let cap_label = risk_label(cap);
        content = content.child(
            el().px(4.0)
                .radius(4.0)
                .fill(t.sidebar_accent)
                .help(format!("tools capped at {cap_label}"))
                .child(
                    text(cap_label)
                        .font(text_px(10.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    }

    if let Some(obs) = observed {
        let metered = observed_cost(s, &agent.id).or(cost);
        let (cost_text, grey, tip) = watch_cost(obs, metered);
        let mut cell = text(cost_text)
            .font(xs_num)
            .color(t.fg_tertiary)
            .help(tip);
        if grey {
            cell = cell.opacity(0.60);
        }
        content = content.child(cell);
    } else if let Some(bucket) = cost {
        let short = cost_short(&[bucket]);
        if short != "—" {
            let mut cell = text(short).font(xs_num).color(t.fg_tertiary);
            if let Some(tip) = cost_title(bucket) {
                cell = cell.help(tip);
            }
            content = content.child(cell);
        }
    }

    if let Some(counts_str) = job_pty_counts(&agent.activity) {
        content = content.child(
            text(counts_str)
                .font(xs_num)
                .color(t.fg_tertiary)
                .help("running jobs · PTYs"),
        );
    }

    if !agent.model.is_empty() {
        let short = short_model(&agent.model);
        if !short.is_empty() {
            content = content.child(
                text(short)
                    .font(text_px(11.0, 16.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .shrink_by(24.0)
                    .min_w(0.0)
                    .max_w(112.0)
                    .truncate()
                    .group_opacity(1.0, 0.0)
                    .help_when_truncated(agent.model.clone()),
            );
        }
    }

    // Machine badge when connected to a multi-machine mesh (`MachineChip`).
    if let Some(machine_sess) = sessions
        .iter()
        .find(|x| x.id == agent.id)
        .or_else(|| sessions.iter().find(|x| x.id == agent.parent))
        && let Some(machine_name) = row_machine_name(machine_sess, s.pickers.mesh.as_ref())
    {
        content = content.child(
            el().max_w(112.0)
                .shrink_by(4.0)
                .min_w(0.0)
                .px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.muted.alpha(0.65))
                .help(format!(
                    "runs on {machine_name} · epoch {}",
                    machine_sess.epoch
                ))
                .child(
                    text(machine_name)
                        .font(text_px(10.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }

    // Compact relative age (`12s`, `3m`, `2h`, `5d`), with verbose `money::ago` tooltip.
    if let Some(ts_ms) = ago_from(agent).and_then(parse_iso_ms) {
        let now_ms = effective_now_ms(s);
        let compact = age_short(ts_ms, now_ms);
        let verbose = ago(ts_ms, now_ms);
        content = content.child(
            text(compact)
                .font(xs_num)
                .color(t.fg_tertiary)
                .help(verbose),
        );
    }

    // Outer `.hover_group()` container with subtle `1px` vertical tree guide line(s) and
    // sibling hover-revealed `SidebarPopoutButton` (`top-1 right-1`, never inside the link).
    let mut wrap = col()
        .key(format!("sidebar/sub-wrap/{}", agent.id))
        .w_full()
        .min_w(0.0)
        .hover_group()
        .child(content);

    for level in 1..=depth {
        let guide_x = 13.0 + ((level - 1) as f32) * 12.0;
        if guide_x + 2.0 < pad_left {
            wrap = wrap.child(
                el().key(format!("sidebar/sub-guide/{}/{level}", agent.id))
                    .pin(Some(guide_x), Some(0.0), None, Some(0.0))
                    .w(1.0)
                    .fill(t.sidebar_border)
                    .a11y_hidden(),
            );
        }
    }

    let popout_key = format!("sidebar/sub-popout/{}", agent.id);
    wrap = wrap.child(
        el().key(format!("sidebar/sub-popout-wrap/{}", agent.id))
            .pin(None, Some(2.0), Some(4.0), None)
            .child(sidebar_popout_button(t, &popout_key, opens)),
    );

    wrap
}

/// Watch-only state indicator (`WatchDot` in `ObservedBar.tsx`).
fn watch_dot(t: Tok, state: ObservedState, ring_color: Color) -> El {
    let inner = match state {
        ObservedState::Completed => icons::check(10.0, t.status_success_fg),
        ObservedState::Running => pulse_dot(6.0, t.status_success_fg),
        ObservedState::RequiresAction => el()
            .size(6.0, 6.0)
            .radius(9999.0)
            .fill(t.status_warning_fg)
            .a11y_hidden(),
        ObservedState::Failed => el()
            .size(6.0, 6.0)
            .radius(9999.0)
            .fill(t.status_danger_fg)
            .a11y_hidden(),
        ObservedState::Cancelled => el()
            .size(6.0, 6.0)
            .radius(9999.0)
            .fill(t.fg_tertiary)
            .a11y_hidden(),
        ObservedState::Pending | ObservedState::Idle => el()
            .size(6.0, 6.0)
            .radius(9999.0)
            .border(1.5, ring_color)
            .opacity(0.45)
            .a11y_hidden(),
        ObservedState::Unknown => el()
            .size(6.0, 6.0)
            .radius(9999.0)
            .border(1.0, ring_color)
            .border_dash(2.0, 1.5)
            .opacity(0.60)
            .a11y_hidden(),
    };
    el().w(16.0)
        .h(16.0)
        .center()
        .help(observed_label(state))
        .child(inner)
}

/// Sidebar status colour (`stateTone` in `AgentTree.tsx`).
fn state_tone(t: Tok, agent: &AgentInfo) -> Color {
    match &agent.state {
        AgentState::Running => t.status_success_fg,
        AgentState::Approval { .. } | AgentState::Awaiting { .. } => t.status_warning_fg,
        AgentState::Error => t.status_danger_fg,
        AgentState::Idle | AgentState::Cancelled => {
            if agent.activity.activity == SessionActivityState::Waiting {
                t.status_warning_fg
            } else {
                t.fg_tertiary
            }
        }
    }
}

fn state_word(state: &AgentState) -> String {
    match state {
        AgentState::Idle => "idle".to_owned(),
        AgentState::Running => "running".to_owned(),
        AgentState::Awaiting { from } => format!("awaiting {from}"),
        AgentState::Approval { tool } => format!("approval: {tool}"),
        AgentState::Error => "error".to_owned(),
        AgentState::Cancelled => "cancelled".to_owned(),
    }
}

fn observed_label(state: ObservedState) -> &'static str {
    match state {
        ObservedState::Pending => "pending",
        ObservedState::Running => "running",
        ObservedState::RequiresAction => "waiting on you",
        ObservedState::Idle => "idle",
        ObservedState::Completed => "finished",
        ObservedState::Failed => "failed",
        ObservedState::Cancelled => "stopped",
        ObservedState::Unknown => "lost contact",
    }
}

fn source_tag(source: ObservedSource) -> &'static str {
    match source {
        ObservedSource::OmpTask => "omp task",
        ObservedSource::Rfd => "ACP",
        ObservedSource::OpencodeExt | ObservedSource::OpencodeTask => "opencode",
    }
}

fn risk_label(cap: Risk) -> &'static str {
    match cap {
        Risk::ReadOnly => "read-only",
        Risk::Mutating => "mutating",
        Risk::Destructive => "destructive",
    }
}

/// Deterministic mineral accent for a stream label (`streamColor` in `lib/session-tree.ts`).
fn stream_color(t: Tok, label: &str) -> Color {
    let trimmed = label.trim();
    if let Some(rest) = trimmed.strip_prefix('s')
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
        && let Ok(n) = rest.parse::<usize>()
    {
        if n == 0 {
            return t.fg_accent;
        }
        return match (n - 1) % 8 {
            0 => t.chart_1,
            1 => t.chart_2,
            2 => t.chart_3,
            3 => t.chart_4,
            4 => t.chart_5,
            5 => t.chart_6,
            6 => t.chart_7,
            _ => t.chart_8,
        };
    }
    t.chart_1
}

/// Watch-only child cost cell (`watchCost` in `lib/session-tree.ts`).
fn watch_cost(obs: &ObservedMeta, metered: Option<&CostBucket>) -> (String, bool, &'static str) {
    let reported = obs
        .detail
        .as_object()
        .and_then(|o| o.get("cost"))
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite());

    let money = metered.and_then(|b| {
        let s = cost_short(&[b]);
        (s != "—").then_some(s)
    });

    match obs.cost_rule {
        CostRule::Counted => (
            money
                .or_else(|| reported.map(usd))
                .unwrap_or_else(|| "—".to_owned()),
            false,
            "counted — not in the harness’s own total",
        ),
        CostRule::InsideParent => {
            if let Some(r) = reported {
                (
                    usd(r),
                    true,
                    "inside parent — already in the harness’s own total",
                )
            } else {
                ("—".to_owned(), true, "not reported by the harness")
            }
        }
        CostRule::DisplayOnly => (
            "—".to_owned(),
            true,
            "reported by the harness, not counted",
        ),
        CostRule::Unreported => ("—".to_owned(), true, "not reported by the harness"),
    }
}

/// Format a harness-reported float USD figure with `format_cents` (`usd` in `lib/money.ts`).
fn usd(n: f64) -> String {
    let nanos = (n * 1e9).round() as i128;
    format_cents(&Money {
        currency: "USD".to_owned(),
        nanos: nanos.to_string(),
    })
}

/// `2 jobs · 1 pty`; `None` when nothing runs (`counts` in `components/chat/broadcast.ts`).
fn job_pty_counts(activity: &SessionActivity) -> Option<String> {
    if activity.jobs == 0 && activity.ptys == 0 {
        return None;
    }
    let mut parts: Vec<String> = Vec::with_capacity(2);
    if activity.jobs > 0 {
        let plural = if activity.jobs == 1 { "" } else { "s" };
        parts.push(format!("{} job{plural}", activity.jobs));
    }
    if activity.ptys > 0 {
        let plural = if activity.ptys == 1 { "" } else { "s" };
        parts.push(format!("{} pty{plural}", activity.ptys));
    }
    Some(parts.join(" · "))
}

/// Full tooltip model label (`modelLabel` in `components/agents/sessions.ts`).
fn model_label_full(agent: &AgentInfo) -> String {
    let model = if agent.model.is_empty() {
        "model unknown"
    } else {
        agent.model.as_str()
    };
    match agent.agent.as_deref().filter(|a| !a.is_empty()) {
        Some(harness) => format!("{harness} · {model}"),
        None => model.to_owned(),
    }
}

/// Compact model id (`shortModel` in `components/sidebar/harnessGlyph.tsx`, falling back to
/// `composer_meta::model_label::model_labels` for display names).
fn short_model(model: &str) -> String {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains(char::is_whitespace) {
        return model_labels(trimmed, None).short;
    }

    let lower = trimmed.to_ascii_lowercase();
    let after_slash = lower.rsplit('/').next().unwrap_or(&lower);
    let base = after_slash.split('@').next().unwrap_or(after_slash);

    let stripped = strip_date_or_latest_suffix(base);
    let no_claude = stripped.strip_prefix("claude-").unwrap_or(stripped);
    let normalized = if let Some(rest) = no_claude.strip_prefix("deepseek") {
        format!("ds{rest}")
    } else {
        no_claude.to_owned()
    };

    dot_hyphen_version(&normalized)
}

fn strip_date_or_latest_suffix(s: &str) -> &str {
    if let Some(stem) = s.strip_suffix("-latest") {
        return stem;
    }
    let b = s.as_bytes();
    // `-YYYY-MM-DD` (11 bytes)
    if b.len() > 11 {
        let tail = &b[b.len() - 11..];
        if tail[0] == b'-'
            && tail[1..5].iter().all(u8::is_ascii_digit)
            && tail[5] == b'-'
            && tail[6..8].iter().all(u8::is_ascii_digit)
            && tail[8] == b'-'
            && tail[9..11].iter().all(u8::is_ascii_digit)
        {
            return &s[..b.len() - 11];
        }
    }
    // `-YYYYMMDD` (9 bytes)
    if b.len() > 9 {
        let tail = &b[b.len() - 9..];
        if tail[0] == b'-' && tail[1..9].iter().all(u8::is_ascii_digit) {
            return &s[..b.len() - 9];
        }
    }
    s
}

/// Replace `(^|-)(\d+)-(\d)(?=$|-)` with `$1$2.$3` (e.g. `opus-5-5` -> `opus-5.5`).
fn dot_hyphen_version(s: &str) -> String {
    let parts: Vec<&str> = s.split('-').collect();
    let mut out: Vec<String> = Vec::with_capacity(parts.len());
    let mut i = 0;
    while i < parts.len() {
        if i + 1 < parts.len()
            && !parts[i].is_empty()
            && parts[i].bytes().all(|b| b.is_ascii_digit())
            && parts[i + 1].len() == 1
            && parts[i + 1].as_bytes()[0].is_ascii_digit()
        {
            out.push(format!("{}.{}", parts[i], parts[i + 1]));
            i += 2;
        } else {
            out.push(parts[i].to_owned());
            i += 1;
        }
    }
    out.join("-")
}
