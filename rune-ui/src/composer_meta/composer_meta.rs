//! Port of `crates/desktop/ui/src/components/chat/ComposerMeta.tsx` and
//! `crates/desktop/ui/src/components/chat/composer-icons.ts`.
//!
//! Includes:
//! - `composer_meta` (the top-right 12 px strip: subscription `UsagePaceBar` / compact limit text /
//!   `~$44` cost glance opening `cost_dialog`)
//! - `usage_pace_bar` (46×5 px track + pace fill + 1.5×5 px internal elapsed tick)
//! - `context_ring` (24×24 vector circle + clockwise arc from 12 o'clock)
//! - `context_button` / `context_button_view` / `context_popover_body` (Epochs compact/shake/clear
//!   and Fractal/Log tail stats/trim/panel/clear)
//! - `approval_shield` / `approval_shield_view` (shield icon + approvals radio popover + always-ask)

use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::Duration;

use rune::{
    Align, Color, Cursor, Cx, El, LineCap, Shadow, Shape, Side, TextStyle, Tx, canvas, col, el,
    hairline, row, text,
};

use crate::app::{Route, State};
use crate::icons;
use crate::theme::{Tok, tok};
use crate::wire::methods;
use crate::wire::types::{CompactStyle, LogIndexStatus, LogIndexState, MemoryMode};

use super::approvals_level::{
    AlwaysAskEntry, ApprovalLevel, ApprovalsChoice, ShieldState, always_ask_entries,
    always_ask_summary, always_ask_where, approvals_choice, approvals_off, shield_state,
};
use super::context_meter::{ContextReading, TailContextReading, reading_for_session};
use super::context_picker::open_context_picker;
use super::model_search::is_harness_session;
use super::money::{cost_glance, cost_title, fmt_bytes, now_ms};
use super::subscription_limit::{
    LimitGlance, LimitPace, LimitTone, PaceTone, is_agy_harness, resolve_model_provider,
    resolve_subscription_limit, subscription_limit_row_id,
};

/// Composer bar icon button box (`size-9 rounded-full shrink-0` = 36 px).
pub const COMPOSER_ICON_BOX: f32 = 36.0;
/// Composer bar icon glyph size (`size-[18px]`).
pub const COMPOSER_ICON: f32 = 18.0;
/// Composer bar icon stroke width.
pub const COMPOSER_ICON_STROKE: f32 = 2.0;

/// Pace bar geometry (`ComposerMeta.tsx` lines 217–220).
pub const PACE_BAR_WIDTH_PX: f32 = 46.0;
pub const PACE_BAR_HEIGHT_PX: f32 = 5.0;
pub const PACE_TICK_WIDTH_PX: f32 = 1.5;
pub const PACE_TICK_HEIGHT_PX: f32 = 5.0;

/// How long a first tap on Clear stays armed before it disarms itself (`ComposerMeta.tsx` line 574).
pub const CLEAR_CONFIRM_MS: u64 = 4_000;

/// What the composer's top row shows: the binding subscription usage limit or the cost glance.
#[derive(Clone, Debug, PartialEq)]
pub enum MetaData {
    Cost {
        short: String,
        exact: String,
        title: String,
    },
    Limit(LimitGlance),
}

/// Epochs compaction styles offered in the Context popover (`Exclude<CompactStyle, 'clear'>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompactPick {
    Snap,
    Cut,
    Summary,
}

impl CompactPick {
    pub const ALL: [Self; 3] = [Self::Snap, Self::Cut, Self::Summary];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Snap => "snap",
            Self::Cut => "cut",
            Self::Summary => "summary",
        }
    }

    pub const fn title_case(self) -> &'static str {
        match self {
            Self::Snap => "Snap",
            Self::Cut => "Cut",
            Self::Summary => "Summary",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Snap => "keep older turns as images",
            Self::Cut => "drop older turns, keep the recent ones",
            Self::Summary => "fold older turns into a summary",
        }
    }

    pub const fn to_wire(self) -> CompactStyle {
        match self {
            Self::Snap => CompactStyle::Snap,
            Self::Cut => CompactStyle::Cut,
            Self::Summary => CompactStyle::Summary,
        }
    }
}

/// A popover row action (`ComposerMeta.tsx` line 565).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContextAction {
    Compact(CompactPick),
    TrimNow,
    Shake,
    Clear,
    OpenPanel,
}

fn ktok(n: u64) -> String {
    format!("{}k", ((n as f64) / 1000.0).round() as u64)
}

fn kb_round(bytes: u64) -> u64 {
    ((bytes as f64) / 1000.0).round() as u64
}

/// The ring's tone for epochs: muted, then warning from 80 % and danger from 95 % of the window.
pub fn context_tone(pct: Option<u32>, t: &Tok) -> Color {
    match pct {
        None => t.fg_tertiary,
        Some(p) if p < 80 => t.fg_tertiary,
        Some(p) if p < 95 => t.status_warning_fg,
        Some(_) => t.status_danger_fg,
    }
}

/// Tail ring tone for Fractal / Log: muted below the low mark, normal from the low mark up
/// (never warning/danger).
pub fn tail_tone(tail_bytes: u64, tail_low: Option<u64>, tail_high: Option<u64>, t: &Tok) -> Color {
    let Some(high) = tail_high else {
        return t.fg_tertiary;
    };
    let Some(low) = tail_low else {
        return t.fg_tertiary;
    };
    if high == 0 || tail_bytes == 0 || tail_bytes < low {
        t.fg_tertiary
    } else {
        t.fg_secondary
    }
}

/// Verbatim tail size formatted for the popover and tooltip: `24 / 64 KB`, or `24 KB` when the
/// high mark is unknown.
pub fn format_tail(tail_bytes: u64, tail_high: Option<u64>) -> String {
    match tail_high.filter(|&h| h > 0) {
        Some(high) => format!("{} / {} KB", kb_round(tail_bytes), kb_round(high)),
        None => format!("{} KB", kb_round(tail_bytes)),
    }
}

/// Log index status text for the popover: `ready`, `building 42 %`, `rebuilding 42 %`, `off`, `error`.
pub fn format_log_index_state(status: &LogIndexStatus) -> String {
    match status.state {
        LogIndexState::Ready => "ready".to_owned(),
        LogIndexState::Building => format!("building {} %", status.percent),
        LogIndexState::Rebuilding => format!("rebuilding {} %", status.percent),
        LogIndexState::Off => "off".to_owned(),
        LogIndexState::Error => "error".to_owned(),
    }
}

/// Resolve the composer's top-right glance for `session` (`useComposerMeta` in `ComposerMeta.tsx`):
/// the binding subscription usage limit when the active model routes through a subscription (or
/// `agy` CLI harness) with usable window data, else `~$44` from `session_cost`, or `None` when
/// there is nothing to show (including `Route::NewChat`).
pub fn resolve_composer_meta(s: &State, session: Option<&str>, now: u64) -> Option<MetaData> {
    let session = session?;
    let sm = s.meta.sessions.get(session)?;
    let effective_agent = sm.agent.as_deref();
    let agy_session = !sm.watching && is_agy_harness(effective_agent);
    let native = effective_agent.is_none() && !sm.watching;
    let model_id = sm.model.as_deref().or(s.meta.default_model.as_deref());

    let cost_info = sm.cost.as_ref().and_then(|c| cost_glance(&c.total));

    let want_row_id = if agy_session {
        Some("agy:cli".to_owned())
    } else if native {
        let provider = resolve_model_provider(model_id, &s.meta.models);
        subscription_limit_row_id(provider.as_deref(), &s.meta.logins, &s.meta.providers)
    } else {
        None
    };

    if want_row_id.is_some() {
        if let Some(limits) = s.meta.usage_limits.as_ref() {
            let effective_now = now.max(limits.generated_at_ms);
            let agy_model = sm
                .harness_model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .or_else(|| {
                    sm.model
                        .as_deref()
                        .filter(|m| Some(*m) != effective_agent)
                });
            if let Some(limit) = resolve_subscription_limit(
                if agy_session { effective_agent } else { None },
                if agy_session { agy_model } else { model_id },
                &s.meta.models,
                &s.meta.logins,
                &s.meta.providers,
                Some(limits),
                effective_now,
                cost_info.as_ref(),
            ) {
                return Some(MetaData::Limit(limit));
            }
        }
    }

    let cost = sm.cost.as_ref()?;
    let glance = cost_info?;
    let title = match cost_title(&cost.total) {
        Some(extra) if !extra.is_empty() => format!("{}\n{extra}", glance.exact),
        _ => glance.exact.clone(),
    };
    Some(MetaData::Cost {
        short: glance.short,
        exact: glance.exact,
        title,
    })
}

/// Compact pace bar (46×5 px) for subscription usage: filled to `pace.used`, with an internal
/// vertical tick (1.5×5 px, never taller than the bar) at `pace.elapsed`.
pub fn usage_pace_bar(pace: &LimitPace, t: &Tok) -> El {
    let fill_frac = ((pace.used.clamp(0.0, 1.0) * 1000.0).round() / 1000.0) as f32;
    let tick_left = (pace.elapsed.clamp(0.0, 1.0) as f32) * (PACE_BAR_WIDTH_PX - PACE_TICK_WIDTH_PX);
    let fill_color = match pace.tone {
        PaceTone::Muted => t.fg_tertiary,
        PaceTone::Amber => t.share_amber,
        PaceTone::Red => t.status_danger_fg,
    };

    // `relative inline-block shrink-0 overflow-hidden rounded-full bg-foreground/15`
    row()
        .w(PACE_BAR_WIDTH_PX)
        .h(PACE_BAR_HEIGHT_PX)
        .radius(999.0)
        .clip_rounded(999.0)
        .fill(t.foreground.alpha(0.15))
        .a11y_hidden()
        .child(
            el().w_frac(fill_frac)
                .h_full()
                .radius(999.0)
                .fill(fill_color),
        )
        .child(
            el().absolute(tick_left, 0.0)
                .w(PACE_TICK_WIDTH_PX)
                .h(PACE_TICK_HEIGHT_PX)
                .fill(t.foreground.alpha(0.80))
                .box_shadow(Shadow {
                    x: -1.0,
                    y: 0.0,
                    blur: 0.0,
                    spread: 0.0,
                    color: t.bg_elevated,
                    inset: false,
                })
                .box_shadow(Shadow {
                    x: 1.0,
                    y: 0.0,
                    blur: 0.0,
                    spread: 0.0,
                    color: t.bg_elevated,
                    inset: false,
                }),
        )
}

/// CONTRACT.md seam (`crate::composer_meta::composer_meta`):
///
/// The thin 12 px row inside the top of the composer box, above the text: the binding subscription
/// usage limit (pace bar + `%` when the window period is known, else compact text fallback) or
/// `~$44`, right-aligned, subdued, borderless.
///
/// On `Route::NewChat` or when there is nothing to show, returns a hidden empty element. When
/// `s.meta.voice_recording` is true, keeps its 12 px height invisibly so the box does not jump.
pub fn composer_meta(s: &State, cx: &mut Cx<State>) -> El {
    let session = match &s.route {
        Route::NewChat | Route::View(_) => None,
        Route::Session(id) => Some(id.as_str()),
    };
    let Some(meta) = resolve_composer_meta(s, session, now_ms()) else {
        return row().key("composer-meta/strip").hidden(true);
    };
    let t = tok(cx);
    let hidden = s.meta.voice_recording;

    let inner = match meta {
        MetaData::Limit(limit) => {
            if let Some(pace) = limit.pace {
                let (fg, weight) = match pace.tone {
                    PaceTone::Muted => (t.fg_tertiary, 400.0),
                    PaceTone::Amber => (t.share_amber, 400.0),
                    PaceTone::Red => (t.status_danger_fg, 500.0),
                };
                let mut btn = row()
                    .key("composer-meta/limit")
                    .role("button")
                    .label(limit.aria_label)
                    .help(limit.title)
                    .focusable(!hidden)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .items_center()
                    .gap(6.0) // `gap-1.5`
                    .radius((t.radius - 4.0).max(2.0)) // `rounded-sm`
                    .hover_brightness(1.15)
                    .child(usage_pace_bar(&pace, t))
                    .child(
                        text(pace.pct_text)
                            .font(TextStyle::new(11.0, weight).lh(12.0).features("'tnum' 1"))
                            .color(fg),
                    );
                if !hidden {
                    btn = btn.on_press(|s: &mut State, _tx: &mut Tx| {
                        s.meta.cost_dialog_open = true;
                    });
                }
                btn
            } else {
                let (fg, weight) = match limit.tone {
                    LimitTone::Ok => (t.fg_tertiary, 400.0),
                    LimitTone::Warn => (t.status_warning_fg, 400.0),
                    LimitTone::Limited => (t.status_danger_fg, 500.0),
                };
                let mut btn = row()
                    .key("composer-meta/limit")
                    .role("button")
                    .label(limit.aria_label)
                    .help(limit.title)
                    .focusable(!hidden)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .items_center()
                    .radius((t.radius - 4.0).max(2.0))
                    .hover_brightness(1.15)
                    .child(
                        text(limit.text)
                            .font(TextStyle::new(11.0, weight).lh(12.0).features("'tnum' 1"))
                            .color(fg),
                    );
                if !hidden {
                    btn = btn.on_press(|s: &mut State, _tx: &mut Tx| {
                        s.meta.cost_dialog_open = true;
                    });
                }
                btn
            }
        }
        MetaData::Cost {
            short,
            exact,
            title,
        } => {
            let mut btn = row()
                .key("composer-meta/cost")
                .role("button")
                .label(format!("Cost {exact}"))
                .help(title)
                .focusable(!hidden)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .items_center()
                .radius((t.radius - 4.0).max(2.0))
                .hover_brightness(1.2)
                .child(
                    text(short)
                        .font(TextStyle::new(11.0, 400.0).lh(12.0).features("'tnum' 1"))
                        .color(t.fg_tertiary),
                );
            if !hidden {
                btn = btn.on_press(|s: &mut State, _tx: &mut Tx| {
                    s.meta.cost_dialog_open = true;
                });
            }
            btn
        }
    };

    // `flex h-3 items-center justify-end gap-2 px-1 text-[11px] leading-3 text-fg-tertiary tabular-nums`
    let mut strip = row()
        .key("composer-meta/strip")
        .w_full()
        .h(12.0)
        .items_center()
        .justify_end()
        .gap(8.0)
        .px(4.0)
        .child(inner);
    if hidden {
        strip = strip.opacity(0.0).a11y_hidden();
    }
    strip
}

/// A faint full circle with the used fraction drawn over it clockwise from 12 o'clock (`pct`,
/// clamped to 0–100). Matches `ContextRing` in `ComposerMeta.tsx` (`viewBox="0 0 24 24"`, `r=8`,
/// `strokeWidth=2`, `strokeLinecap="round"`, track opacity `0.28`).
pub fn context_ring(pct: Option<u32>, size: f32, color: Color) -> El {
    const CX: f32 = 12.0;
    const CY: f32 = 12.0;
    const R: f32 = 8.0;
    const TRACK_SEGMENTS: usize = 48;

    let used = (pct.unwrap_or(0).min(100) as f32) / 100.0;
    let track: Vec<[f32; 2]> = (0..TRACK_SEGMENTS)
        .map(|i| {
            let a = (i as f32 / TRACK_SEGMENTS as f32) * TAU - FRAC_PI_2;
            [CX + R * a.cos(), CY + R * a.sin()]
        })
        .collect();

    let mut shape = Shape::new().view_box(24.0, 24.0).stroke_with(
        track,
        true,
        COMPOSER_ICON_STROKE,
        LineCap::Round,
        color.alpha(color.a * 0.28),
    );

    if used > 0.0 {
        let closed = used >= 0.9999;
        let steps = ((used * TRACK_SEGMENTS as f32).ceil() as usize).max(2);
        let arc: Vec<[f32; 2]> = if closed {
            (0..TRACK_SEGMENTS)
                .map(|i| {
                    let a = (i as f32 / TRACK_SEGMENTS as f32) * TAU - FRAC_PI_2;
                    [CX + R * a.cos(), CY + R * a.sin()]
                })
                .collect()
        } else {
            (0..=steps)
                .map(|i| {
                    let frac = i as f32 / steps as f32;
                    let a = -FRAC_PI_2 + frac * used * TAU;
                    [CX + R * a.cos(), CY + R * a.sin()]
                })
                .collect()
        };
        shape = shape.stroke_with(arc, closed, COMPOSER_ICON_STROKE, LineCap::Round, color);
    }

    canvas(shape).size(size, size).a11y_hidden()
}

/// Capabilities helper mirroring `sessionCaps(agent)` for the context popover actions.
struct ContextCaps {
    can_compact: bool,
    compact_why: Option<&'static str>,
    can_shake: bool,
    shake_why: Option<&'static str>,
    can_panel: bool,
    panel_why: Option<&'static str>,
    can_clear: bool,
    clear_why: Option<&'static str>,
}

fn context_caps(agent: Option<&str>, has_session: bool) -> ContextCaps {
    if !has_session {
        let why = Some("Available once the chat starts");
        return ContextCaps {
            can_compact: false,
            compact_why: why,
            can_shake: false,
            shake_why: why,
            can_panel: false,
            panel_why: why,
            can_clear: false,
            clear_why: why,
        };
    }
    if is_harness_session(agent) {
        let why = Some("Not supported by external harnesses");
        return ContextCaps {
            can_compact: false,
            compact_why: why,
            can_shake: false,
            shake_why: why,
            can_panel: false,
            panel_why: why,
            can_clear: false,
            clear_why: why,
        };
    }
    ContextCaps {
        can_compact: true,
        compact_why: None,
        can_shake: true,
        shake_why: None,
        can_panel: true,
        panel_why: None,
        can_clear: true,
        clear_why: None,
    }
}

fn clear_row(
    can_clear: bool,
    clear_why: Option<&'static str>,
    armed: bool,
    t: &Tok,
    on_clear: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let subtitle = if !can_clear {
        clear_why.unwrap_or("")
    } else if armed {
        "This drops the whole conversation"
    } else {
        "Drop the conversation, keep this chat's settings"
    };
    let mut row_el = col()
        .key("composer-meta/context-clear")
        .role("button")
        .w_full()
        .min_h(36.0)
        .items_start()
        .justify_center()
        .px(8.0)
        .py(6.0)
        .radius(t.radius - 2.0)
        .focusable(can_clear)
        .disabled(!can_clear)
        .press_on_return()
        .child(
            text(if armed { "Tap again to clear" } else { "Clear" })
                .font(TextStyle::new(13.0, 500.0).lh(18.0))
                .color(if armed {
                    t.primary_foreground
                } else {
                    t.status_danger_fg
                }),
        )
        .child(
            text(subtitle)
                .font(TextStyle::new(11.0, 400.0).lh(15.0))
                .color(if armed {
                    t.primary_foreground.alpha(0.85)
                } else {
                    t.fg_tertiary
                }),
        );

    if armed {
        row_el = row_el
            .fill(t.status_danger_fg)
            .hover_fill(t.status_danger_fg.alpha(0.90))
            .press_fill(t.status_danger_fg.alpha(0.85));
    } else if can_clear {
        row_el = row_el
            .cursor(Cursor::Pointer)
            .hover_fill(t.foreground.alpha(0.06))
            .press_fill(t.foreground.alpha(0.09));
    } else {
        row_el = row_el.opacity(0.45);
        if let Some(why) = clear_why {
            row_el = row_el.help(why);
        }
    }

    if can_clear {
        row_el = row_el.on_press(move |s: &mut State, tx: &mut Tx| {
            if s.meta.context_clear_armed {
                s.meta.disarm_clear();
                s.meta.context_clear_wake_armed = false;
                tx.cancel_wake(crate::bg::wake_keys::COMPOSER_META_CLEAR);
                on_clear(s, tx);
            } else {
                s.meta.arm_clear();
                s.meta.context_clear_wake_armed = true;
                tx.wake_after_key(
                    crate::bg::wake_keys::COMPOSER_META_CLEAR,
                    Duration::from_millis(CLEAR_CONFIRM_MS),
                );
            }
        });
    }
    row_el
}

fn compact_icon(pick: CompactPick, color: Color) -> El {
    match pick {
        CompactPick::Snap => icons::images(16.0, color),
        CompactPick::Cut => icons::scissors(16.0, color),
        CompactPick::Summary => icons::scroll_text(16.0, color),
    }
}

fn tail_stats_rows(reading: &TailContextReading, tone: Color, t: &Tok) -> El {
    let xs = TextStyle::new(12.0, 400.0).lh(16.0);
    let xs_num = TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1");
    let has_high = reading.tail_high.is_some_and(|h| h > 0);
    let has_low_tick = matches!(
        (reading.tail_low, reading.tail_high),
        (Some(low), Some(high)) if high > 0 && low > 0 && low < high
    );

    let mut tail_col = col().w_full().gap(4.0).child(
        row()
            .w_full()
            .items_baseline()
            .justify_between()
            .gap(8.0)
            .child(text("Tail").font(xs).color(t.fg_tertiary))
            .child(
                text(format_tail(reading.tail_bytes, reading.tail_high))
                    .font(xs_num)
                    .color(t.fg_secondary),
            ),
    );

    if let Some(high) = reading.tail_high.filter(|&h| h > 0) {
        let pct_frac = (reading.pct.unwrap_or(0).min(100) as f32) / 100.0;
        let mut meter = row()
            .key("composer-meta/tail-meter")
            .role("meter")
            .label("Tail fill")
            .range_value(reading.tail_bytes as f64, 0.0, high as f64)
            .w_full()
            .h(4.0)
            .radius(999.0)
            .clip_rounded(999.0)
            .fill(t.foreground.alpha(0.10))
            .child(el().w_frac(pct_frac).h_full().radius(999.0).fill(tone));
        if has_low_tick {
            if let Some(low) = reading.tail_low {
                let left = (low as f32) / (high as f32);
                meter = meter.child(
                    el().pin(None, Some(0.0), None, Some(0.0))
                        .left_frac(left)
                        .w(1.0)
                        .fill(t.fg_tertiary.alpha(0.80)),
                );
            }
        }
        tail_col = tail_col.child(meter);
    }

    let _ = has_high;
    let mut rows = col()
        .w_full()
        .gap(4.0)
        .px(8.0)
        .pt(4.0)
        .pb(6.0)
        .child(tail_col)
        .child(
            row()
                .w_full()
                .items_baseline()
                .justify_between()
                .gap(8.0)
                .child(text("Trims so far").font(xs).color(t.fg_tertiary))
                .child(
                    text(reading.generation.to_string())
                        .font(xs_num)
                        .color(t.fg_secondary),
                ),
        );

    if matches!(reading.mode, MemoryMode::Log) {
        rows = rows.child(
            row()
                .w_full()
                .items_baseline()
                .justify_between()
                .gap(8.0)
                .child(text("Markers").font(xs).color(t.fg_tertiary))
                .child(
                    text(reading.view_lines.to_string())
                        .font(xs_num)
                        .color(t.fg_secondary),
                ),
        );
        if let Some(status) = reading.log_status.as_ref() {
            rows = rows.child(
                row()
                    .w_full()
                    .items_baseline()
                    .justify_between()
                    .gap(8.0)
                    .child(text("Log index").font(xs).color(t.fg_tertiary))
                    .child(
                        text(format_log_index_state(status))
                            .font(xs_num)
                            .color(t.fg_secondary),
                    ),
            );
        }
    } else {
        let unit = if reading.view_lines == 1 {
            "line"
        } else {
            "lines"
        };
        rows = rows.child(
            row()
                .w_full()
                .items_baseline()
                .justify_between()
                .gap(8.0)
                .child(text("View").font(xs).color(t.fg_tertiary))
                .child(
                    text(format!(
                        "{} {unit} · {}",
                        reading.view_lines,
                        fmt_bytes(reading.view_bytes)
                    ))
                    .font(xs_num)
                    .color(t.fg_secondary),
                ),
        );
    }

    rows
}

/// The context popover's content body (`ContextPopoverBody` in `ComposerMeta.tsx`).
pub fn context_popover_body(
    s: &State,
    cx: &mut Cx<State>,
    reading: Option<&ContextReading>,
    mode: Option<&MemoryMode>,
    agent: Option<&str>,
    has_session: bool,
    on_action: impl Fn(&mut State, ContextAction, &mut Tx) + Clone + 'static,
) -> El {
    let t = tok(cx);
    let caps = context_caps(agent, has_session);
    let armed = s.meta.context_clear_armed;

    let tail = reading.and_then(ContextReading::as_tail);
    let effective_mode = tail
        .map(|tr| &tr.mode)
        .or_else(|| mode.filter(|m| matches!(m, MemoryMode::Endless | MemoryMode::Log)));

    if let Some(tail_mode) = effective_mode {
        let is_log = matches!(tail_mode, MemoryMode::Log);
        let tone = tail.map_or(t.fg_tertiary, |tr| {
            tail_tone(tr.tail_bytes, tr.tail_low, tr.tail_high, t)
        });

        let mut header = row()
            .w_full()
            .items_baseline()
            .justify_between()
            .gap(8.0)
            .px(8.0)
            .pt(6.0)
            .child(
                text(if is_log { "Log" } else { "Fractal" })
                    .font(TextStyle::new(13.0, 500.0).lh(18.0))
                    .color(t.fg_primary),
            );
        if let Some(pct) = tail.and_then(|tr| tr.pct) {
            header = header.child(
                text(format!("{pct}%"))
                    .font(TextStyle::new(11.0, 400.0).lh(16.0).features("'tnum' 1"))
                    .color(t.fg_tertiary),
            );
        }

        let mut trim_btn = col()
            .key("composer-meta/context-trim")
            .role("button")
            .w_full()
            .min_h(36.0)
            .items_start()
            .justify_center()
            .px(8.0)
            .py(6.0)
            .radius(t.radius - 2.0)
            .focusable(caps.can_compact)
            .disabled(!caps.can_compact)
            .press_on_return()
            .child(
                text("Trim now")
                    .font(TextStyle::new(13.0, 500.0).lh(18.0))
                    .color(t.fg_primary),
            )
            .child(
                text(if caps.can_compact {
                    "Cut the verbatim tail back to the low mark"
                } else {
                    caps.compact_why.unwrap_or("")
                })
                .font(TextStyle::new(11.0, 400.0).lh(15.0))
                .color(t.fg_tertiary),
            );
        if caps.can_compact {
            let act = on_action.clone();
            trim_btn = trim_btn
                .cursor(Cursor::Pointer)
                .hover_fill(t.foreground.alpha(0.06))
                .press_fill(t.foreground.alpha(0.09))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.meta.disarm_clear();
                    s.meta.context_clear_wake_armed = false;
                    tx.cancel_wake(crate::bg::wake_keys::COMPOSER_META_CLEAR);
                    act(s, ContextAction::TrimNow, tx);
                });
        } else {
            trim_btn = trim_btn.opacity(0.45);
            if let Some(why) = caps.compact_why {
                trim_btn = trim_btn.help(why);
            }
        }

        let panel_sub = if caps.can_panel {
            if is_log {
                "Inspect markers, tail and settings"
            } else {
                "Inspect view, recall and settings"
            }
        } else {
            caps.panel_why.unwrap_or("")
        };
        let mut panel_btn = col()
            .key("composer-meta/context-open-panel")
            .role("button")
            .w_full()
            .min_h(36.0)
            .items_start()
            .justify_center()
            .px(8.0)
            .py(6.0)
            .radius(t.radius - 2.0)
            .focusable(caps.can_panel)
            .disabled(!caps.can_panel)
            .press_on_return()
            .child(
                text("Open context panel")
                    .font(TextStyle::new(13.0, 500.0).lh(18.0))
                    .color(t.fg_primary),
            )
            .child(
                text(panel_sub)
                    .font(TextStyle::new(11.0, 400.0).lh(15.0))
                    .color(t.fg_tertiary),
            );
        if caps.can_panel {
            let act = on_action.clone();
            panel_btn = panel_btn
                .cursor(Cursor::Pointer)
                .hover_fill(t.foreground.alpha(0.06))
                .press_fill(t.foreground.alpha(0.09))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.meta.disarm_clear();
                    s.meta.context_clear_wake_armed = false;
                    tx.cancel_wake(crate::bg::wake_keys::COMPOSER_META_CLEAR);
                    act(s, ContextAction::OpenPanel, tx);
                });
        } else {
            panel_btn = panel_btn.opacity(0.45);
            if let Some(why) = caps.panel_why {
                panel_btn = panel_btn.help(why);
            }
        }

        let act_clear = on_action;
        let mut body = col().w_full().child(header);
        if let Some(tr) = tail {
            body = body.child(tail_stats_rows(tr, tone, t));
        }
        return body
            .child(hairline(t.border_subtle).my(4.0))
            .child(trim_btn)
            .child(panel_btn)
            .child(clear_row(caps.can_clear, caps.clear_why, armed, t, move |s, tx| {
                act_clear(s, ContextAction::Clear, tx);
            }));
    }

    // Epochs mode
    let epochs = reading.and_then(ContextReading::as_epochs);
    let pct = epochs.and_then(|e| e.pct);
    let tone = context_tone(pct, t);
    let bar_fill = if tone == t.fg_tertiary {
        t.fg_secondary
    } else {
        tone
    };

    let mut header = row()
        .w_full()
        .items_baseline()
        .justify_between()
        .gap(8.0)
        .px(8.0)
        .pt(6.0)
        .child(
            text("Context")
                .font(TextStyle::new(13.0, 500.0).lh(18.0))
                .color(t.fg_primary),
        );
    if let Some(e) = epochs {
        let mut stats = String::new();
        if e.estimated {
            stats.push_str("≈ ");
        }
        stats.push_str(&ktok(e.used));
        if e.limit > 0 {
            stats.push_str(&format!(" of {}", ktok(e.limit)));
        }
        if let Some(p) = pct {
            stats.push_str(&format!(" · {p}%"));
        }
        header = header.child(
            text(stats)
                .font(TextStyle::new(11.0, 400.0).lh(16.0).features("'tnum' 1"))
                .color(t.fg_tertiary)
                .truncate(),
        );
    }

    let pct_frac = (pct.unwrap_or(0).min(100) as f32) / 100.0;
    let bar = row()
        .mx(8.0)
        .mt(8.0)
        .mb(6.0)
        .h(4.0)
        .radius(999.0)
        .clip_rounded(999.0)
        .fill(t.foreground.alpha(0.10))
        .child(el().w_frac(pct_frac).h_full().radius(999.0).fill(bar_fill));

    // Compact row with 3 icon buttons (`snap`, `cut`, `summary`) + dynamic hover caption.
    let mut compact_bar = row()
        .w_full()
        .items_center()
        .gap(2.0)
        .child(
            text("Compact")
                .font(TextStyle::new(13.0, 500.0).lh(18.0))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0),
        );

    for pick in CompactPick::ALL {
        let aria = format!("Compact: {} — {}", pick.as_str(), pick.description());
        let tip = if caps.can_compact {
            aria.clone()
        } else {
            caps.compact_why.unwrap_or("").to_owned()
        };
        let mut icon_btn = row()
            .key(format!("composer-meta/compact-{}", pick.as_str()))
            .role("button")
            .label(aria)
            .help(tip)
            .size(36.0, 36.0)
            .center()
            .radius(t.radius - 2.0)
            .focusable(caps.can_compact)
            .disabled(!caps.can_compact)
            .press_on_return()
            .child(compact_icon(pick, t.fg_secondary));
        if caps.can_compact {
            let act = on_action.clone();
            icon_btn = icon_btn
                .cursor(Cursor::Pointer)
                .hover_fill(t.foreground.alpha(0.06))
                .press_fill(t.foreground.alpha(0.09))
                .hover_delays(Duration::from_millis(80), Duration::from_millis(60))
                .on_hover_change(move |s: &mut State, hovered: bool, tx: &mut Tx| {
                    let prev = s.meta.context_compact_hint;
                    if hovered {
                        s.meta.context_compact_hint = Some(pick);
                    } else if s.meta.context_compact_hint == Some(pick) {
                        s.meta.context_compact_hint = None;
                    }
                    if s.meta.context_compact_hint == prev {
                        tx.live_only();
                    }
                })
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.meta.disarm_clear();
                    s.meta.context_clear_wake_armed = false;
                    tx.cancel_wake(crate::bg::wake_keys::COMPOSER_META_CLEAR);
                    act(s, ContextAction::Compact(pick), tx);
                });
        } else {
            icon_btn = icon_btn.opacity(0.40);
        }
        compact_bar = compact_bar.child(icon_btn);
    }

    let caption = if !caps.can_compact {
        caps.compact_why.unwrap_or("").to_owned()
    } else if let Some(h) = s.meta.context_compact_hint {
        format!("{} — {}", h.title_case(), h.description())
    } else {
        "Fold older turns: snap, cut or summary".to_owned()
    };

    let compact_row = col()
        .w_full()
        .px(8.0)
        .pt(2.0)
        .pb(6.0)
        .radius(t.radius - 2.0)
        .child(compact_bar)
        .child(
            text(caption)
                .font(TextStyle::new(11.0, 400.0).lh(15.0))
                .color(t.fg_tertiary)
                .truncate()
                .w_full(),
        );

    let mut shake_btn = col()
        .key("composer-meta/context-shake")
        .role("button")
        .w_full()
        .min_h(36.0)
        .items_start()
        .justify_center()
        .px(8.0)
        .py(6.0)
        .radius(t.radius - 2.0)
        .focusable(caps.can_shake)
        .disabled(!caps.can_shake)
        .press_on_return()
        .child(
            text("Shake…")
                .font(TextStyle::new(13.0, 500.0).lh(18.0))
                .color(t.fg_primary),
        )
        .child(
            text(if caps.can_shake {
                "Pick what to drop: tool output, files, images"
            } else {
                caps.shake_why.unwrap_or("")
            })
            .font(TextStyle::new(11.0, 400.0).lh(15.0))
            .color(t.fg_tertiary),
        );
    if caps.can_shake {
        let act = on_action.clone();
        shake_btn = shake_btn
            .cursor(Cursor::Pointer)
            .hover_fill(t.foreground.alpha(0.06))
            .press_fill(t.foreground.alpha(0.09))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.meta.disarm_clear();
                s.meta.context_clear_wake_armed = false;
                tx.cancel_wake(crate::bg::wake_keys::COMPOSER_META_CLEAR);
                act(s, ContextAction::Shake, tx);
            });
    } else {
        shake_btn = shake_btn.opacity(0.45);
        if let Some(why) = caps.shake_why {
            shake_btn = shake_btn.help(why);
        }
    }

    let act_clear = on_action;
    col()
        .w_full()
        .child(header)
        .child(bar)
        .child(compact_row)
        .child(shake_btn)
        .child(clear_row(caps.can_clear, caps.clear_why, armed, t, move |s, tx| {
            act_clear(s, ContextAction::Clear, tx);
        }))
}

/// Props for `context_button_view`.
pub struct ContextButtonViewProps<'a> {
    pub reading: Option<&'a ContextReading>,
    pub mode: Option<&'a MemoryMode>,
    pub agent: Option<&'a str>,
    pub has_session: bool,
    pub open: bool,
}

/// Pure view for the context ring button + its anchored popover (`ContextButtonView`).
pub fn context_button_view(
    s: &State,
    cx: &mut Cx<State>,
    props: ContextButtonViewProps<'_>,
    on_toggle: impl Fn(&mut State, bool, &mut Tx) + Clone + 'static,
    on_action: impl Fn(&mut State, ContextAction, &mut Tx) + Clone + 'static,
) -> El {
    let t = tok(cx);
    let tail = props.reading.and_then(ContextReading::as_tail);
    let effective_tail_mode = tail
        .map(|tr| &tr.mode)
        .or_else(|| props.mode.filter(|m| matches!(m, MemoryMode::Endless | MemoryMode::Log)));
    let pct = props.reading.and_then(ContextReading::pct);

    let tone = if effective_tail_mode.is_some() {
        tail.map_or(t.fg_tertiary, |tr| {
            tail_tone(tr.tail_bytes, tr.tail_low, tr.tail_high, t)
        })
    } else {
        context_tone(pct, t)
    };

    let label = if let Some(tm) = effective_tail_mode {
        let name = if matches!(tm, MemoryMode::Log) {
            "Log"
        } else {
            "Fractal"
        };
        match tail {
            None => format!("{name} context"),
            Some(tr) => match tr.pct {
                Some(p) => format!("{name} · Tail {} ({p}%)", format_tail(tr.tail_bytes, tr.tail_high)),
                None => format!("{name} · Tail {}", format_tail(tr.tail_bytes, tr.tail_high)),
            },
        }
    } else {
        match pct {
            None => "Context".to_owned(),
            Some(p) => format!("Context {p}% used"),
        }
    };

    let trigger_key = "composer-meta/context-trigger";
    let open = props.open;
    let toggle_trigger = on_toggle.clone();
    let mut trigger = row()
        .key(trigger_key)
        .role("button")
        .label(label.clone())
        .help(label)
        .expanded(open)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(COMPOSER_ICON_BOX, COMPOSER_ICON_BOX)
        .center()
        .radius(999.0)
        .fill(if open {
            t.foreground.alpha(0.06)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.foreground.alpha(0.06))
        .press_fill(t.foreground.alpha(0.09))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            toggle_trigger(s, !open, tx);
        })
        .child(context_ring(pct, COMPOSER_ICON, tone));

    if open {
        let close_outside = on_toggle.clone();
        let close_esc = on_toggle;
        let popover = col()
            .key("composer-meta/context-popover")
            .w(288.0) // `w-72`
            .padding(4.0) // `p-1`
            .radius(t.radius)
            .fill(t.popover)
            .border(1.0, t.border)
            .shadow(4.0, 12.0, t.foreground.alpha(0.12))
            .anchored_fit(trigger_key, Side::Top, Align::Start, 8.0)
            .modal_tx(true, move |s: &mut State, tx: &mut Tx| {
                close_outside(s, false, tx);
            })
            .on_escape(move |s: &mut State, tx: &mut Tx| {
                close_esc(s, false, tx);
            })
            .child(context_popover_body(
                s,
                cx,
                props.reading,
                props.mode,
                props.agent,
                props.has_session,
                on_action,
            ));
        trigger = trigger.child(popover);
    }

    trigger
}

/// Stateful `ContextButton` mounted on the composer bar between the MCP button and the shield.
pub fn context_button(s: &State, cx: &mut Cx<State>) -> El {
    let session = match &s.route {
        Route::NewChat | Route::View(_) => None,
        Route::Session(id) => Some(id.clone()),
    };
    let reading = session
        .as_deref()
        .and_then(|sid| reading_for_session(s, sid));
    let sm = session.as_deref().and_then(|sid| s.meta.sessions.get(sid));
    let mode = sm.and_then(|m| m.memory_mode.as_ref());
    let agent = match session.as_deref() {
        Some(_) => sm.and_then(|m| m.agent.as_deref()),
        None => s.meta.draft_harness.as_deref(),
    };

    let sid_for_act = session.clone();
    context_button_view(
        s,
        cx,
        ContextButtonViewProps {
            reading: reading.as_ref(),
            mode,
            agent,
            has_session: session.is_some(),
            open: s.meta.context_menu_open,
        },
        |s: &mut State, next: bool, tx: &mut Tx| {
            if next {
                s.meta.context_menu_open = true;
            } else {
                s.meta.close_context_menu();
                if s.meta.context_clear_wake_armed {
                    s.meta.context_clear_wake_armed = false;
                    tx.cancel_wake(crate::bg::wake_keys::COMPOSER_META_CLEAR);
                }
            }
        },
        move |s: &mut State, action: ContextAction, tx: &mut Tx| {
            s.meta.close_context_menu();
            if s.meta.context_clear_wake_armed {
                s.meta.context_clear_wake_armed = false;
                tx.cancel_wake(crate::bg::wake_keys::COMPOSER_META_CLEAR);
            }
            let Some(sid) = sid_for_act.clone() else {
                return;
            };
            match action {
                ContextAction::OpenPanel => {
                    s.meta.memory_panel_open = true;
                }
                ContextAction::TrimNow => {
                    let sid_done = sid.clone();
                    s.rpc.call::<methods::Compact>((sid, None), move |s, res, tx| {
                        match res {
                            Ok(_) => {
                                s.meta.last_notice = Some("Tail trimmed".to_owned());
                                let sid_mem = sid_done.clone();
                                s.rpc.call::<methods::SessionMemory>(
                                    (sid_mem.clone(),),
                                    move |s, mem_res, tx| {
                                        if let Ok(mem) = mem_res {
                                            s.meta.sessions.entry(sid_mem).or_default().memory =
                                                Some(mem);
                                            tx.instant();
                                        }
                                    },
                                );
                            }
                            Err(e) => {
                                s.meta.last_notice = Some(e.to_string());
                            }
                        }
                        tx.instant();
                    });
                }
                ContextAction::Shake => {
                    open_context_picker(s, sid, None, None, None);
                }
                ContextAction::Clear => {
                    s.rpc.call::<methods::Compact>(
                        (sid, Some(CompactStyle::Clear)),
                        |s, res, tx| {
                            if let Err(e) = res {
                                s.meta.last_notice = Some(e.to_string());
                                tx.instant();
                            }
                        },
                    );
                }
                ContextAction::Compact(pick) => {
                    s.rpc.call::<methods::Compact>(
                        (sid, Some(pick.to_wire())),
                        |s, res, tx| {
                            if let Err(e) = res {
                                s.meta.last_notice = Some(e.to_string());
                                tx.instant();
                            }
                        },
                    );
                }
            }
        },
    )
}

/// Props for `approval_shield_view`.
pub struct ApprovalShieldViewProps<'a> {
    pub state: ShieldState,
    pub choice: &'a ApprovalsChoice,
    pub waiting: usize,
    pub always_ask: &'a [AlwaysAskEntry],
    pub open: bool,
}

/// Pure view for the composer's approval shield button + radio popover (`ApprovalShieldView`).
pub fn approval_shield_view(
    _s: &State,
    cx: &mut Cx<State>,
    props: ApprovalShieldViewProps<'_>,
    on_toggle: impl Fn(&mut State, bool, &mut Tx) + Clone + 'static,
    on_pick: impl Fn(&mut State, ApprovalLevel, &mut Tx) + Clone + 'static,
    on_jump: impl Fn(&mut State, &mut Tx) + 'static,
    on_always_ask: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let (tone, plain_label, icon_el) = match props.state {
        ShieldState::On => (
            t.fg_tertiary,
            "Approvals on: asks before risky tools",
            icons::shield_check(COMPOSER_ICON, t.fg_tertiary),
        ),
        ShieldState::Off => (
            t.status_danger_fg,
            "Approvals off: runs freely",
            icons::shield_off(COMPOSER_ICON, t.status_danger_fg),
        ),
        ShieldState::Waiting => (
            t.status_danger_fg,
            "Waiting on your approval",
            icons::shield(COMPOSER_ICON, t.status_danger_fg),
        ),
    };
    let _ = tone;

    let summary = always_ask_summary(props.always_ask);
    let label = if props.state == ShieldState::Off && !props.always_ask.is_empty() {
        format!("Approvals off · always ask: {summary}")
    } else {
        plain_label.to_owned()
    };

    let trigger_key = "composer-meta/shield-trigger";
    let open = props.open;
    let toggle_trigger = on_toggle.clone();
    let mut trigger = row()
        .key(trigger_key)
        .role("button")
        .label(label.clone())
        .help(label)
        .expanded(open)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(COMPOSER_ICON_BOX, COMPOSER_ICON_BOX)
        .center()
        .radius(999.0)
        .fill(if open {
            t.foreground.alpha(0.06)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.foreground.alpha(0.06))
        .press_fill(t.foreground.alpha(0.09))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            toggle_trigger(s, !open, tx);
        })
        .child(icon_el);

    if open {
        let close_outside = on_toggle.clone();
        let close_esc = on_toggle;

        let mut body = col()
            .key("composer-meta/shield-popover")
            .w(256.0) // `w-64`
            .padding(4.0) // `p-1`
            .radius(t.radius)
            .fill(t.popover)
            .border(1.0, t.border)
            .shadow(4.0, 12.0, t.foreground.alpha(0.12))
            .anchored_fit(trigger_key, Side::Top, Align::Start, 8.0)
            .modal_tx(true, move |s: &mut State, tx: &mut Tx| {
                close_outside(s, false, tx);
            })
            .on_escape(move |s: &mut State, tx: &mut Tx| {
                close_esc(s, false, tx);
            });

        if props.waiting > 0 {
            body = body.child(
                row()
                    .key("composer-meta/shield-jump")
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .items_center()
                    .px(8.0)
                    .py(6.0)
                    .radius(t.radius - 2.0)
                    .hover_fill(t.foreground.alpha(0.06))
                    .press_fill(t.foreground.alpha(0.09))
                    .on_press(on_jump)
                    .child(
                        text(format!("{} waiting: jump to it", props.waiting))
                            .font(TextStyle::new(13.0, 400.0).lh(18.0))
                            .color(t.status_danger_fg),
                    ),
            );
        }

        let heading = match props.choice.note.as_deref() {
            Some(note) => format!("Approvals for this chat · {note}"),
            None => "Approvals for this chat".to_owned(),
        };
        body = body.child(
            row()
                .w_full()
                .px(8.0)
                .pt(6.0)
                .pb(4.0)
                .child(
                    text(heading)
                        .font(TextStyle::new(11.0, 400.0).lh(16.0))
                        .color(t.fg_tertiary),
                ),
        );

        let mut group = col()
            .w_full()
            .role("radiogroup")
            .label("Approvals for this chat");
        for opt in &props.choice.options {
            let checked = props.choice.value == Some(opt.value);
            let disabled = props.choice.disabled;
            let level = opt.value;
            let mut item = row()
                .key(format!("composer-meta/shield-level-{}", level.as_str()))
                .role("radio")
                .checked(checked)
                .w_full()
                .items_center()
                .gap(8.0)
                .px(8.0)
                .py(6.0)
                .radius(t.radius - 2.0)
                .focusable(!disabled)
                .disabled(disabled)
                .press_on_return()
                .child(
                    el().size(14.0, 14.0)
                        .center()
                        .opacity(if checked { 1.0 } else { 0.0 })
                        .child(icons::check(14.0, t.fg_primary)),
                )
                .child(
                    text(opt.long.clone())
                        .font(TextStyle::new(13.0, 400.0).lh(18.0))
                        .color(t.fg_primary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );
            if disabled {
                item = item.opacity(0.50);
            } else {
                let pick = on_pick.clone();
                item = item
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.foreground.alpha(0.06))
                    .press_fill(t.foreground.alpha(0.09))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        pick(s, level, tx);
                    });
            }
            group = group.child(item);
        }
        body = body.child(group);

        if !props.always_ask.is_empty() {
            let where_line = always_ask_where(props.always_ask);
            body = body.child(
                col()
                    .key("composer-meta/shield-always-ask")
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .items_start()
                    .px(8.0)
                    .py(6.0)
                    .radius(t.radius - 2.0)
                    .hover_fill(t.foreground.alpha(0.06))
                    .press_fill(t.foreground.alpha(0.09))
                    .on_press(on_always_ask)
                    .child(
                        text(format!("Always ask: {summary}"))
                            .font(TextStyle::new(13.0, 400.0).lh(18.0))
                            .color(t.fg_primary)
                            .w_full()
                            .wrap(),
                    )
                    .child(
                        text(where_line)
                            .font(TextStyle::new(11.0, 400.0).lh(15.0))
                            .color(t.fg_tertiary)
                            .w_full()
                            .wrap(),
                    ),
            );
        }

        trigger = trigger.child(body);
    }

    trigger
}

/// Stateful `ApprovalShield` mounted left of the composer bar, after the context button.
pub fn approval_shield(s: &State, cx: &mut Cx<State>) -> El {
    let session = match &s.route {
        Route::NewChat | Route::View(_) => None,
        Route::Session(id) => Some(id.clone()),
    };
    let sm = session.as_deref().and_then(|sid| s.meta.sessions.get(sid));
    let remote_draft = session.is_none()
        && s.meta
            .draft_engine
            .as_deref()
            .is_some_and(|e| !e.is_empty());

    let base = match session.as_deref() {
        Some(_) => sm.and_then(|m| m.approvals.as_ref()),
        None => s
            .meta
            .draft_approvals
            .as_ref()
            .or_else(|| (!remote_draft).then_some(s.meta.own_approvals.as_ref()).flatten()),
    };

    let reading = if session.is_none() {
        base.map(|b| crate::wire::types::ApprovalsState {
            global: b.global,
            session: s.meta.draft_approvals_override.unwrap_or(b.global),
            pin: s.meta.draft_approvals_override,
        })
    } else {
        base.cloned()
    };

    let owner = match session.as_deref() {
        Some(_) => sm
            .filter(|m| !m.here)
            .and_then(|m| m.owner_label.as_deref()),
        None => remote_draft.then_some(s.meta.draft_engine.as_deref()).flatten(),
    };
    let offline = sm.is_some_and(|m| m.owner_offline);
    let old_owner = sm.is_some_and(|m| m.owner_old);

    let choice = approvals_choice(owner, offline, reading.as_ref(), old_owner);

    let own_fallback = match session.as_deref() {
        Some(_) => sm
            .filter(|m| m.here)
            .and_then(|_| s.meta.own_approvals.as_ref()),
        None => (!remote_draft)
            .then_some(s.meta.own_approvals.as_ref())
            .flatten(),
    };
    let waiting_list = sm.map_or(&[][..], |m| m.pending_approvals.as_slice());
    let state = shield_state(
        waiting_list.len(),
        approvals_off(reading.as_ref(), own_fallback),
    );

    let always_ask_state = match session.as_deref() {
        Some(_) => sm.and_then(|m| m.always_ask.as_ref()),
        None => s.meta.draft_always_ask.as_ref(),
    };
    let always_ask = always_ask_entries(always_ask_state);

    let sid_pick = session.clone();
    let global_fallback = reading.as_ref().map_or(true, |r| r.global);
    let first_waiting = waiting_list.first().cloned();

    approval_shield_view(
        s,
        cx,
        ApprovalShieldViewProps {
            state,
            choice: &choice,
            waiting: waiting_list.len(),
            always_ask: &always_ask,
            open: s.meta.shield_menu_open,
        },
        |s: &mut State, next: bool, _tx: &mut Tx| {
            s.meta.shield_menu_open = next;
        },
        move |s: &mut State, level: ApprovalLevel, _tx: &mut Tx| {
            s.meta.shield_menu_open = false;
            let Some(sid) = sid_pick.clone() else {
                s.meta.draft_approvals_override = match level {
                    ApprovalLevel::Default => None,
                    ApprovalLevel::On => Some(true),
                    ApprovalLevel::Off => Some(false),
                };
                return;
            };
            let (enabled, clear_pin) = match level {
                ApprovalLevel::On => (true, None),
                ApprovalLevel::Off => (false, None),
                ApprovalLevel::Default => (global_fallback, Some(true)),
            };
            let sid_done = sid.clone();
            s.rpc.call::<methods::SetApprovals>(
                (Some(sid), enabled, clear_pin),
                move |s, res, tx| {
                    match res {
                        Ok(st) => {
                            s.meta.sessions.entry(sid_done).or_default().approvals = Some(st);
                        }
                        Err(e) => {
                            s.meta.last_notice = Some(e.to_string());
                        }
                    }
                    tx.instant();
                },
            );
        },
        move |s: &mut State, tx: &mut Tx| {
            s.meta.shield_menu_open = false;
            if let Some(id) = first_waiting.as_deref() {
                tx.scroll_center(format!("prompt-card/{id}"));
            } else {
                s.meta.last_notice = Some("The approval card is not in this view".to_owned());
            }
        },
        |s: &mut State, _tx: &mut Tx| {
            s.meta.shield_menu_open = false;
            s.meta.last_notice = Some("Open Tools sheet for always-ask settings".to_owned());
        },
    )
}
