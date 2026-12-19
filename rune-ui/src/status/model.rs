//! Status dot tone/pulse logic, `live_state` (5 s grace), `KIND_TAG`, Plucked-Cord
//! cubic-Bezier sparkline math, and pure formatting/model helpers for status chips.
//!
//! Lane: `status-bar`.
//! React sources:
//! - `crates/desktop/ui/src/components/status/model.ts`
//! - `crates/desktop/ui/src/store/{event-rate,events-status,public-shares}.ts`
//! - `crates/desktop/ui/src/components/status/{PauseAll,NoticeHistory}.tsx`
//! - `crates/desktop/ui/src/components/window/DesktopViewingPill.tsx`

#![allow(dead_code)]

use std::f32::consts::PI;
use std::fmt::Write as _;

use rune::Color;

use crate::rpc::ConnState;
use crate::status::NoticeKind;
use crate::theme::Tok;
use crate::wire::types::{
    ApprovalStatus, EndpointView, ReceiverView, Share, ShareSource, ShareState,
};

/// Status dot semantic tone (`model.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Attn,
    Idle,
    Down,
}

/// Computed status dot appearance (`model.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dot {
    pub tone: Tone,
    pub pulse: bool,
}

/// 5 s grace window: a stream that received any event within `LIVE_MS` reads as `Open`
/// even while the socket state is temporarily reconnecting (`model.ts:LIVE_MS`).
pub const LIVE_MS: u64 = 5_000;

/// Full-width Plucked-Cord sparkline dimensions (`184 × 14`).
pub const SPARK_FULL_W: f32 = 184.0;

/// Compact Plucked-Cord sparkline width while a notice occupies the center (`46 × 14`).
pub const SPARK_COMPACT_W: f32 = 46.0;

/// Sparkline height (`14 px`).
pub const SPARK_H: f32 = 14.0;

/// Minimum energy threshold below which the Plucked-Cord transverse wave is considered settled.
pub const SPARK_ENERGY_EPS: f32 = 0.008;

/// Length of the 1-second event-rate ring buffer (`60` seconds).
pub const RATE_BUCKETS: usize = 60;

/// Trailing window (seconds) used to compute the `ev/s` readout (`event-rate.ts:RATE_WINDOW`).
pub const RATE_WINDOW: usize = 5;

/// Danger threshold for expiring public shares (`30 minutes`, `public-shares.ts`).
pub const SHARE_DANGER_WINDOW_MS: u64 = 30 * 60 * 1_000;

/// Returns `true` when the connection state represents a lost link (`reconnecting` or `closed`).
#[inline]
pub fn is_down(state: ConnState) -> bool {
    matches!(state, ConnState::Reconnecting | ConnState::Closed)
}

/// Compute the 5 s grace-adjusted connection state (`model.ts:liveState`).
///
/// If the link already reports `Open`, returns `Open`. Otherwise, if any event has arrived
/// within `LIVE_MS` (`5_000 ms`) of `now_ms`, returns `Open` so transient drops do not flicker
/// the status indicator.
pub fn live_state(state: ConnState, last_rx_ms: u64, now_ms: u64) -> ConnState {
    if state == ConnState::Open {
        return ConnState::Open;
    }
    if last_rx_ms > 0 && now_ms.saturating_sub(last_rx_ms) < LIVE_MS {
        return ConnState::Open;
    }
    state
}

/// Compute the engine status dot tone and whether it should pulse (`model.ts:dotOf`).
///
/// Priority:
/// 1. `Reconnecting | Closed` -> `Down`, pulse = true
/// 2. `Connecting` -> `Idle`, pulse = true
/// 3. `needs_you > 0` -> `Attn`, pulse = false
/// 4. `rate > 0` -> `Ok`, pulse = true
/// 5. Otherwise -> `Ok`, pulse = false
pub fn dot_of(state: ConnState, needs_you: usize, rate: f32) -> Dot {
    if is_down(state) {
        return Dot {
            tone: Tone::Down,
            pulse: true,
        };
    }
    if state == ConnState::Connecting {
        return Dot {
            tone: Tone::Idle,
            pulse: true,
        };
    }
    if needs_you > 0 {
        return Dot {
            tone: Tone::Attn,
            pulse: false,
        };
    }
    Dot {
        tone: Tone::Ok,
        pulse: rate > 0.0,
    }
}

/// Resolve the theme color for a [`Tone`] (`parts.tsx:DOT_COLOR`).
pub fn dot_color(tone: Tone, t: &Tok) -> Color {
    match tone {
        Tone::Ok => t.success,
        Tone::Attn => t.warning,
        Tone::Idle => t.fg_tertiary,
        Tone::Down => t.danger,
    }
}

/// Pill styling for a [`NoticeKind`] (`model.ts:KIND_TAG` + `parts.tsx:KindTag`).
#[derive(Clone, Copy, Debug)]
pub struct KindTagStyle {
    pub label: &'static str,
    pub fg: Color,
    pub bg: Color,
}

/// Resolve label, foreground, and tinted background for a [`NoticeKind`].
pub fn kind_tag_style(kind: NoticeKind, t: &Tok) -> KindTagStyle {
    match kind {
        NoticeKind::Info => KindTagStyle {
            label: "info",
            fg: t.fg_secondary,
            bg: t.layer_2,
        },
        NoticeKind::Done => KindTagStyle {
            label: "done",
            fg: t.success,
            bg: t.success_bg,
        },
        NoticeKind::Warn => KindTagStyle {
            label: "warn",
            fg: t.warning,
            bg: t.warning_bg,
        },
        NoticeKind::Error => KindTagStyle {
            label: "error",
            fg: t.danger,
            bg: t.danger_bg,
        },
        NoticeKind::Progress => KindTagStyle {
            label: "working",
            fg: t.fg_secondary,
            bg: t.layer_2,
        },
    }
}

/// Whole seconds remaining until `at_ms`, rounded up (`model.ts:secondsUntil`).
pub fn seconds_until(at_ms: Option<u64>, now_ms: u64) -> Option<u64> {
    let at = at_ms?;
    let diff = at.saturating_sub(now_ms);
    Some(diff.div_ceil(1_000))
}

/// 1-2-1 smoothing pass preserving endpoints (`model.ts:smooth`).
pub fn smooth_buckets(buckets: &[u32]) -> Vec<f32> {
    let n = buckets.len();
    if n == 0 {
        return Vec::new();
    }
    if n < 3 {
        return buckets.iter().map(|&v| v as f32).collect();
    }
    let mut out = Vec::with_capacity(n);
    out.push(buckets[0] as f32);
    for i in 1..(n - 1) {
        let prev = buckets[i - 1] as f32;
        let curr = buckets[i] as f32;
        let next = buckets[i + 1] as f32;
        out.push(prev * 0.22 + curr * 0.56 + next * 0.22);
    }
    out.push(buckets[n - 1] as f32);
    out
}

/// Remaining damped transverse wave energy for a Plucked-Cord snap (`model.ts:sparkPoints`).
///
/// - `snap_dir == 0`: `0.0` (at rest)
/// - `snap_dir < 0` (retracting on notice arrival): `exp(-age * 5.8)`
/// - `snap_dir > 0` (stretching on notice clear): `exp(-age * 7.5) * 0.25`
#[inline]
pub fn spark_energy(snap_dir: i8, snap_age_s: f32) -> f32 {
    if snap_dir == 0 {
        return 0.0;
    }
    let age = snap_age_s.max(0.0);
    if snap_dir < 0 {
        (-age * 5.8).exp()
    } else {
        (-age * 7.5).exp() * 0.25
    }
}

/// Compute Plucked-Cord sparkline points for `buckets` inside `(w, h)` (`model.ts:sparkPoints`).
///
/// Applies the 1-2-1 smoothing pass, maps values onto `[1.5, h - 1.5]`, and overlays the
/// damped transverse travelling wave (`exp(-age * 5.8)` / `sin(age * 46 - u * 7.5)`) plus
/// right-side compression bunching on retract (`snap_dir == -1`).
pub fn spark_points(
    buckets: &[u32],
    w: f32,
    h: f32,
    snap_dir: i8,
    snap_age_s: f32,
) -> Vec<(f32, f32)> {
    let vals = smooth_buckets(buckets);
    let n = vals.len();
    if n == 0 {
        return Vec::new();
    }
    let max_val = vals.iter().copied().fold(1.0_f32, f32::max);
    let energy = spark_energy(snap_dir, snap_age_s);
    let age = snap_age_s.max(0.0);
    let denom = (n.saturating_sub(1)).max(1) as f32;
    let y_min = 1.2_f32;
    let y_max = (h - 1.2).max(y_min);
    let span_y = (h - 3.0).max(0.0);

    let mut pts = Vec::with_capacity(n);
    for (i, &v) in vals.iter().enumerate() {
        let u = i as f32 / denom;
        let mut x = u * w;
        let mut y = h - 1.5 - (v / max_val) * span_y;

        if energy > SPARK_ENERGY_EPS {
            let bunch = if snap_dir < 0 {
                (PI * (1.0 - u)).sin() * (1.0 - age * 4.2).max(0.0) * 14.0 * (1.0 - u)
            } else {
                0.0
            };
            x = (x + bunch).min(w);
            let env = (PI * (1.0 - u).powf(0.75)).sin() * (1.0 - u * 0.85);
            y += (age * 46.0 - u * 7.5).sin() * env * energy * 3.4;
        }

        pts.push((x, y.clamp(y_min, y_max)));
    }
    pts
}

/// Build the cubic-Bezier SVG stroke path and closed gradient-fill area path from `buckets`
/// (`model.ts:sparkPaths`, Catmull-Rom-style tangents with `tension = 0.18`).
pub fn spark_paths(
    buckets: &[u32],
    w: f32,
    h: f32,
    snap_dir: i8,
    snap_age_s: f32,
) -> (String, String) {
    let pts = spark_points(buckets, w, h, snap_dir, snap_age_s);
    spark_paths_from_points(&pts, h)
}

/// Convert precomputed sparkline points into `(stroke_d, area_d)` SVG paths (`model.ts:sparkPaths`).
pub fn spark_paths_from_points(pts: &[(f32, f32)], h: f32) -> (String, String) {
    let n = pts.len();
    if n == 0 {
        return (String::new(), String::new());
    }
    let y_min = 1.2_f32;
    let y_max = (h - 1.2).max(y_min);
    let tension = 0.18_f32;

    let mut line = String::with_capacity(n * 32);
    let _ = write!(line, "M {:.2},{:.2}", pts[0].0, pts[0].1);

    if n == 1 {
        let _ = write!(line, " L {:.2},{:.2}", pts[0].0 + 0.5, pts[0].1);
    } else {
        for i in 0..(n - 1) {
            let p0 = pts[i.saturating_sub(1)];
            let p1 = pts[i];
            let p2 = pts[i + 1];
            let p3 = pts[(i + 2).min(n - 1)];

            let cp1x = p1.0 + (p2.0 - p0.0) * tension;
            let cp1y = (p1.1 + (p2.1 - p0.1) * tension).clamp(y_min, y_max);
            let cp2x = p2.0 - (p3.0 - p1.0) * tension;
            let cp2y = (p2.1 - (p3.1 - p1.1) * tension).clamp(y_min, y_max);

            let _ = write!(
                line,
                " C {:.2},{:.2} {:.2},{:.2} {:.2},{:.2}",
                cp1x, cp1y, cp2x, cp2y, p2.0, p2.1
            );
        }
    }

    let first = pts[0];
    let last = pts[n - 1];
    let mut area = String::with_capacity(line.len() + 36);
    area.push_str(&line);
    let _ = write!(area, " L {:.2},{:.2} L {:.2},{:.2} Z", last.0, h, first.0, h);

    (line, area)
}

/// Average events per second over the last `RATE_WINDOW` (5) completed buckets
/// (`event-rate.ts:eventRate`).
pub fn event_rate(buckets: &[u32]) -> f32 {
    if buckets.is_empty() {
        return 0.0;
    }
    let start = buckets.len().saturating_sub(RATE_WINDOW);
    let sum: u32 = buckets[start..].iter().copied().sum();
    sum as f32 / RATE_WINDOW as f32
}

/// Format an `ev/s` number (`model.ts:formatRate`).
///
/// - `>= 10`: rounded integer (`"12"`)
/// - `> 0`: one decimal (`"0.4"`, `"3.2"`)
/// - `0`: `"0"`
pub fn format_rate(rate: f32) -> String {
    if !rate.is_finite() || rate <= 0.0 {
        return "0".to_string();
    }
    if rate >= 10.0 {
        format!("{}", rate.round() as u64)
    } else {
        format!("{rate:.1}")
    }
}

/// Format Unix epoch milliseconds as local `HH:MM` (matches `NoticeHistory.tsx:hhmm`).
pub fn hhmm(ms: u64) -> String {
    let offset_ms = crate::sidebar::session_tree::local_utc_offset_ms();
    let shifted_secs = (ms as i64).saturating_add(offset_ms).div_euclid(1_000);
    let secs_in_day = shifted_secs.rem_euclid(86_400) as u64;
    let h = secs_in_day / 3_600;
    let m = (secs_in_day % 3_600) / 60;
    format!("{h:02}:{m:02}")
}

/// Format relative elapsed time for `PauseAll` (`PauseAll.tsx:pausedWhen`).
pub fn paused_when(since_ms: Option<u64>, now_ms: u64) -> String {
    let Some(since) = since_ms else {
        return String::new();
    };
    let s = now_ms.saturating_sub(since) / 1_000;
    if s < 60 {
        "just now".to_string()
    } else if s < 3_600 {
        format!("{}m ago", s / 60)
    } else if s < 86_400 {
        format!("{}h ago", s / 3_600)
    } else {
        format!("{}d ago", s / 86_400)
    }
}

// ---------------------------------------------------------------------------
// DesktopViewingPill formatting (`components/window/DesktopViewingPill.tsx`)
// ---------------------------------------------------------------------------

/// Format canonical display ID (`"display-1"` -> `"Display 1"`, etc.).
pub fn format_display_label(id: &str) -> String {
    if let Some(rest) = id.strip_prefix("display-") {
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
            return format!("Display {rest}");
        }
    }
    if id.is_empty() {
        "Display".to_string()
    } else {
        id.to_string()
    }
}

// ---------------------------------------------------------------------------
// EventsChip / Webhook receiver model (`store/events-status.ts`)
// ---------------------------------------------------------------------------

/// True when the receiver should show the Events chip in the status bar
/// (`events-status.ts:isReceiverActive`).
pub fn is_receiver_active(receiver: Option<&ReceiverView>) -> bool {
    matches!(
        receiver.map(|r| r.state.as_str()),
        Some("live" | "pending" | "offline")
    )
}

/// True when an endpoint is enabled and awaiting user approval (`events-status.ts`).
pub fn is_awaiting_approval(ep: &EndpointView) -> bool {
    ep.enabled && matches!(ep.approval, ApprovalStatus::Pending | ApprovalStatus::Changed)
}

/// Sum rejected delivery counters across a single endpoint (`events-status.ts`).
pub fn total_rejected(ep: &EndpointView) -> u64 {
    ep.counters.rejected.values().copied().sum()
}

/// Sum rejected delivery counters across all endpoints (`events-status.ts`).
pub fn total_rejected_all(endpoints: &[EndpointView]) -> u64 {
    endpoints.iter().map(total_rejected).sum()
}

/// Format an endpoint's short URL path (`events-status.ts:shortenEndpointPath`).
pub fn shorten_endpoint_path(ep: &EndpointView) -> String {
    if ep.id.is_empty() {
        return "(invalid)".to_string();
    }
    let tail = if ep.id.len() > 6 {
        &ep.id[ep.id.len() - 6..]
    } else {
        &ep.id
    };
    format!("/e/…{tail}")
}

/// Relative label for an endpoint's last accepted webhook delivery (`events-status.ts`).
pub fn format_last_delivery(last_ms: Option<u64>, now_ms: u64) -> String {
    let Some(ms) = last_ms else {
        return "never".to_string();
    };
    let diff_s = now_ms.saturating_sub(ms) / 1_000;
    if diff_s < 5 {
        "just now".to_string()
    } else if diff_s < 60 {
        format!("{diff_s}s ago")
    } else if diff_s < 3_600 {
        format!("{}m ago", diff_s / 60)
    } else if diff_s < 86_400 {
        format!("{}h ago", diff_s / 3_600)
    } else {
        format!("{}d ago", diff_s / 86_400)
    }
}

/// Visual tone for the Events receiver chip (`events-status.ts:EventsChipTone`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventsChipTone {
    Live,
    Pending,
    Offline,
}

/// Derived view model for the status-bar `EventsChip` (`events-status.ts:eventsChipModel`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventsChipModel {
    pub tone: EventsChipTone,
    pub label: String,
    pub awaiting_approval: usize,
    pub active_count: usize,
    pub total_accepted: u64,
    pub total_rejected: u64,
}

/// Derive the `EventsChipModel`, or `None` when the receiver is stopped/absent
/// (`events-status.ts:eventsChipModel`).
pub fn events_chip_model(
    receiver: Option<&ReceiverView>,
    endpoints: &[EndpointView],
) -> Option<EventsChipModel> {
    let r = receiver?;
    if !is_receiver_active(Some(r)) {
        return None;
    }
    let awaiting_approval = endpoints.iter().filter(|e| is_awaiting_approval(e)).count();
    let active_count = endpoints
        .iter()
        .filter(|e| e.enabled && e.approval == ApprovalStatus::Approved)
        .count();
    let total_accepted: u64 = endpoints.iter().map(|e| e.counters.accepted).sum();
    let total_rej = total_rejected_all(endpoints);

    let tone = match r.state.as_str() {
        "live" => EventsChipTone::Live,
        "pending" => EventsChipTone::Pending,
        _ => EventsChipTone::Offline,
    };

    let label = if r.state == "offline" {
        "Events offline".to_string()
    } else if r.state == "pending" {
        "Events pending".to_string()
    } else if awaiting_approval > 0 {
        format!("Events · {awaiting_approval} pending")
    } else if active_count > 0 {
        format!("Events ({active_count})")
    } else {
        "Events".to_string()
    };

    Some(EventsChipModel {
        tone,
        label,
        awaiting_approval,
        active_count,
        total_accepted,
        total_rejected: total_rej,
    })
}

// ---------------------------------------------------------------------------
// PublicSharePill model (`store/public-shares.ts`)
// ---------------------------------------------------------------------------

/// Visual tone for the status-bar `PublicSharePill` (`public-shares.ts:PillTone`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharePillTone {
    Live,
    Pending,
    Offline,
    Danger,
    EdgePending,
}

/// Derived view model for the status-bar `PublicSharePill` (`public-shares.ts:pillModel`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharePillModel {
    pub tone: SharePillTone,
    pub label: String,
    pub count: usize,
    pub in_danger: bool,
}

/// True when a share is live, pending, or offline (`public-shares.ts:isActiveShare`).
#[inline]
pub fn is_active_share(share: &Share) -> bool {
    matches!(
        share.state,
        ShareState::Live | ShareState::Pending | ShareState::Offline
    )
}

/// Short host + path display (`public-shares.ts:shareHostPath`).
pub fn share_host_path(share: &Share) -> String {
    let p = if share.path.is_empty() || share.path == "/" {
        ""
    } else {
        share.path.as_str()
    };
    format!("{}{}", share.host, p)
}

/// Human label for a share's source (`public-shares.ts:shareSourceKind`).
pub fn share_source_kind(source: &ShareSource) -> String {
    match source {
        ShareSource::Port(port) => format!(":{port}"),
        ShareSource::Dir(_) => "folder".to_string(),
        ShareSource::Receiver => "receiver".to_string(),
        ShareSource::Mcp => "mcp".to_string(),
        ShareSource::Chat => "chat".to_string(),
    }
}

/// Soonest expiry timestamp (ms) across active shares (`public-shares.ts:soonestExpiryMs`).
pub fn soonest_expiry_ms(shares: &[Share]) -> Option<u64> {
    shares
        .iter()
        .filter(|s| is_active_share(s))
        .filter_map(|s| s.expires_ms)
        .min()
}

/// True when the soonest expiry is within 30 minutes (`public-shares.ts:isInDangerWindow`).
pub fn is_in_danger_window(soonest_ms: Option<u64>, now_ms: u64) -> bool {
    let Some(ms) = soonest_ms else {
        return false;
    };
    let rem = ms.saturating_sub(now_ms);
    rem > 0 && rem < SHARE_DANGER_WINDOW_MS
}

/// Compact countdown string (`"12m"`, `"3h"`, `"2d"`, `"<1m"`, `public-shares.ts:pillTimeLeft`).
pub fn pill_time_left(expires_ms: u64, now_ms: u64) -> String {
    let rem_ms = expires_ms.saturating_sub(now_ms);
    if rem_ms == 0 {
        return "0m".to_string();
    }
    let mins = rem_ms / 60_000;
    if mins < 1 {
        return "<1m".to_string();
    }
    if mins < 60 {
        return format!("{mins}m");
    }
    let hours = rem_ms / 3_600_000;
    if hours < 48 {
        return format!("{hours}h");
    }
    let days = rem_ms / 86_400_000;
    format!("{days}d")
}

/// Derive the `SharePillModel` from live shares, edge-pending banner, and fallback count
/// (`public-shares.ts:pillModel`).
///
/// If `shares` is empty but `fallback_count > 0` (e.g. a headless scene fixture that populated
/// `s.status.active_public_shares` directly), still renders an active pill so scene snapshots
/// reflect `StatusState::active_public_shares`.
pub fn share_pill_model(
    shares: &[Share],
    edge_pending: Option<&str>,
    fallback_count: usize,
    now_ms: u64,
) -> Option<SharePillModel> {
    let active: Vec<&Share> = shares.iter().filter(|s| is_active_share(s)).collect();
    if active.is_empty() {
        if let Some(pending) = edge_pending {
            if !pending.is_empty() {
                return Some(SharePillModel {
                    tone: SharePillTone::EdgePending,
                    label: "Stop pending".to_string(),
                    count: 0,
                    in_danger: false,
                });
            }
        }
        if fallback_count > 0 {
            let label = if fallback_count == 1 {
                "1 live".to_string()
            } else {
                format!("{fallback_count} live")
            };
            return Some(SharePillModel {
                tone: SharePillTone::Live,
                label,
                count: fallback_count,
                in_danger: false,
            });
        }
        return None;
    }

    let count = active.len();
    let has_live = active.iter().any(|s| s.state == ShareState::Live);
    let has_offline = active.iter().any(|s| s.state == ShareState::Offline);
    let all_pending = active.iter().all(|s| s.state == ShareState::Pending);
    let soonest = active.iter().filter_map(|s| s.expires_ms).min();
    let in_danger = is_in_danger_window(soonest, now_ms);

    let tone = if in_danger {
        SharePillTone::Danger
    } else if has_offline && !has_live {
        SharePillTone::Offline
    } else if all_pending {
        SharePillTone::Pending
    } else {
        SharePillTone::Live
    };

    let label = if count == 1 {
        let s = active[0];
        let base = match s.state {
            ShareState::Pending => "Pending".to_string(),
            ShareState::Offline => "Offline".to_string(),
            _ => share_host_path(s),
        };
        if let Some(exp) = s.expires_ms {
            format!("{base} · {}", pill_time_left(exp, now_ms))
        } else {
            base
        }
    } else if all_pending {
        format!("{count} pending")
    } else if has_offline && !has_live {
        format!("{count} offline")
    } else {
        let live_count = active.iter().filter(|s| s.state == ShareState::Live).count();
        if let Some(exp) = soonest {
            format!("{live_count} live · {}", pill_time_left(exp, now_ms))
        } else {
            format!("{live_count} live")
        }
    };

    Some(SharePillModel {
        tone,
        label,
        count,
        in_danger,
    })
}
