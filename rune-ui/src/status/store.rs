//! Status bar store: notices ring buffer & expiry, 60 s event-rate buckets, Plucked-Cord
//! spring physics, pause-all state, desktop-viewing, public-shares, events-blip, and
//! WorkspaceChip transient UI state.
//!
//! Lane: `status-bar`.
//! React sources:
//! - `crates/desktop/ui/src/store/notices.ts`
//! - `crates/desktop/ui/src/store/event-rate.ts`
//! - `crates/desktop/ui/src/store/pause-all.ts`
//! - `crates/desktop/ui/src/store/events-status.ts`
//! - `crates/desktop/ui/src/store/desktop-viewing.ts`
//! - `crates/desktop/ui/src/store/public-shares.ts`
//! - `crates/desktop/ui/src/components/status/StatusBar.tsx` (Plucked-Cord spring & 10 s down timer)

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use rune::{
    Color, LineCap, LineJoin, Live, LiveShape, LiveText, Shape, ShapeGradient, StrokeStyle, Tx,
};

use crate::app::State;
use crate::composer_meta::money::now_ms as wall_now_ms;
use crate::rpc::{ConnState, METHOD_NOT_FOUND_CODE};
use crate::status::model::{
    LIVE_MS, RATE_BUCKETS, SPARK_COMPACT_W, SPARK_ENERGY_EPS, SPARK_FULL_W, SPARK_H, event_rate,
    format_rate, is_active_share, is_down, live_state, pill_time_left, seconds_until,
    soonest_expiry_ms, spark_energy, spark_paths,
};
use crate::status::{DesktopViewingInfo, NoticeItem, NoticeKind, StatusPopover};
use crate::wire::Event;
use crate::wire::methods::{
    DesktopStatus, DesktopStopViewing, EventsList, EventsReceiverDisable, EventsReceiverStatus,
    PauseAllGet, PauseAllSet, SessionsStatus, ShareList, ShareStop,
};
use crate::wire::types::{
    AgentEvent, DesktopViewingEvent, EdgeState, EndpointView, ReceiverView, Share, ShareState,
    StreamControl, UpdatePhase,
};

/// Maximum notice entries retained in history (`store/notices.ts:HISTORY_CAP`).
pub const HISTORY_CAP: usize = 50;

/// Deduplication window for identical `(kind, text, detail)` notices (`store/notices.ts:DEDUPE_MS`).
pub const DEDUPE_MS: u64 = 2_000;

/// Hold duration for dismissed/expiring notices during fade-out (`StatusBar.tsx:FADE_HOLD_MS`).
pub const FADE_HOLD_MS: u64 = 200;

/// Hover/focus hold extension while inspecting the notice slot (`store/notices.ts:HELD_MS`).
pub const HELD_MS: u64 = 10_000;

/// Auto-drop timeout for idle progress notices (`store/notices.ts:PROGRESS_IDLE_MS`).
pub const PROGRESS_IDLE_MS: u64 = 30_000;

/// Duration of the Events chip incoming-delivery blip ring (`store/events-status.ts:1800ms`).
pub const EVENTS_BLIP_MS: u64 = 1_800;

/// Duration down before showing the Relaunch offer (`parts.tsx:RELAUNCH_AFTER_MS`).
pub const RELAUNCH_AFTER_MS: u64 = 10_000;

/// Backoff delays (ms) for retrying failed `pause_all_get` fetches (`store/pause-all.ts`).
const PAUSE_RETRY_MS: [u64; 3] = [2_000, 5_000, 15_000];

/// UI popover keys for right-side status bar pills (not in frozen `StatusPopover`).
pub const POPOVER_DESKTOP_VIEWING: &str = "status/desktop-viewing";
pub const POPOVER_PUBLIC_SHARES: &str = "status/public-shares";
pub const POPOVER_EVENTS: &str = "status/events";

const RIGHT_PILL_POPOVERS: [&str; 3] = [
    POPOVER_DESKTOP_VIEWING,
    POPOVER_PUBLIC_SHARES,
    POPOVER_EVENTS,
];

/// Callback type for notice primary/cancel actions.
pub type NoticeCallback = Rc<dyn Fn(&mut State, &mut Tx)>;

/// Per-share live traffic counters (`store/public-shares.ts:ShareTrafficCounters`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShareTrafficCounters {
    pub requests: u64,
    pub visitors: u64,
    pub last_ms: Option<u64>,
}

/// Snapshot of `store/pause-all.ts` synchronized with `s.status.pause_all`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PauseAllSnapshot {
    pub paused: bool,
    pub set_by: Option<String>,
    pub since_ms: Option<u64>,
    pub pending: bool,
    pub error: Option<String>,
    pub unknown: bool,
    pub retrying: bool,
    pub missing: bool,
}

/// Snapshot of `store/events-status.ts` synchronized with `s.status.events_blip_until_ms`.
#[derive(Clone, Debug, Default)]
pub struct EventsStatusSnapshot {
    pub receiver: Option<ReceiverView>,
    pub endpoints: Vec<EndpointView>,
    pub loading: bool,
    pub error: Option<String>,
    pub blip_seq: u64,
    pub turning_off: bool,
    pub disable_error: Option<String>,
}

/// Snapshot of `store/public-shares.ts` synchronized with `s.status.active_public_shares`.
#[derive(Clone, Debug, Default)]
pub struct PublicSharesSnapshot {
    pub shares: Vec<Share>,
    pub traffic: BTreeMap<String, ShareTrafficCounters>,
    pub edge_pending: Option<String>,
    pub stopping_all: bool,
    pub stopping_id: Option<String>,
    pub last_error: Option<String>,
}

/// Snapshot of `store/desktop-viewing.ts` synchronized with `s.status.desktop_viewing`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopViewingSnapshot {
    pub active_viewers: u32,
    pub displays: Vec<String>,
    pub stopping: bool,
    pub error: Option<String>,
}

/// Active filter selection for `NoticeHistory` popover.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NoticeFilter {
    #[default]
    All,
    Info,
    Done,
    Warn,
    Error,
    Progress,
}

impl NoticeFilter {
    pub fn matches(self, kind: NoticeKind) -> bool {
        match self {
            Self::All => true,
            Self::Info => kind == NoticeKind::Info,
            Self::Done => kind == NoticeKind::Done,
            Self::Warn => kind == NoticeKind::Warn,
            Self::Error => kind == NoticeKind::Error,
            Self::Progress => kind == NoticeKind::Progress,
        }
    }
}

/// Internal runtime state supporting `StatusState` (which is a frozen seam in `status/mod.rs`).
struct ExtraStatusStore {
    // --- Notices ---
    next_notice_seq: u64,
    unread_errors: usize,
    dismissed_ids: BTreeSet<String>,
    notice_actions: BTreeMap<String, NoticeCallback>,
    notice_cancels: BTreeMap<String, NoticeCallback>,
    notice_filter: NoticeFilter,
    notice_enter_seq: u64,
    last_notice_id: Option<String>,

    // --- Event rate ---
    open_count: u32,
    rate_initialized: bool,

    // --- Plucked-Cord sparkline spring ---
    spark_w: f32,
    spark_vel: f32,
    spark_target_w: f32,
    spark_settled: bool,
    spark_last_now_s: Option<f64>,
    spark_had_notice: bool,
    spark_last_color: Option<Color>,
    spark_last_w_bits: u32,
    spark_last_dir: i8,
    spark_last_age_bits: u32,
    spark_last_buckets: Vec<u32>,

    // --- Connection / down timer / update ---
    last_conn_gen: u64,
    last_effective_state: ConnState,
    down_since_ms: Option<u64>,
    relaunch_offered: bool,
    last_retry_sec: Option<u64>,
    updating: bool,
    relaunching: bool,

    // --- Pause-all ---
    pause: PauseAllSnapshot,
    pause_hydrated: bool,
    pause_rev: u64,
    pause_retry_attempt: usize,
    pause_next_retry_ms: u64,

    // --- Events status ---
    events: EventsStatusSnapshot,
    events_fetch_rev: u64,

    // --- Public shares ---
    shares_map: BTreeMap<String, Share>,
    shares_traffic: BTreeMap<String, ShareTrafficCounters>,
    shares_edge_pending: Option<String>,
    shares_stopping_all: bool,
    shares_stopping_id: Option<String>,
    shares_last_error: Option<String>,
    shares_last_tick_label: Option<(String, bool)>,

    // --- Desktop viewing ---
    desktop: DesktopViewingSnapshot,
    desktop_hydrated: bool,

    // --- WorkspaceChip transient UI state ---
    ws_last_active_id: String,
    ws_slide_dir: i8,
    ws_slide_seq: u64,
    ws_action_id: Option<String>,
    ws_renaming_id: Option<String>,
    ws_swipe_accum_x: f32,
    ws_swiped_this_drag: bool,
}

impl Default for ExtraStatusStore {
    fn default() -> Self {
        Self {
            next_notice_seq: 1,
            unread_errors: 0,
            dismissed_ids: BTreeSet::new(),
            notice_actions: BTreeMap::new(),
            notice_cancels: BTreeMap::new(),
            notice_filter: NoticeFilter::All,
            notice_enter_seq: 0,
            last_notice_id: None,

            open_count: 0,
            rate_initialized: false,

            spark_w: SPARK_FULL_W,
            spark_vel: 0.0,
            spark_target_w: SPARK_FULL_W,
            spark_settled: true,
            spark_last_now_s: None,
            spark_had_notice: false,
            spark_last_color: None,
            spark_last_w_bits: 0,
            spark_last_dir: 0,
            spark_last_age_bits: 0,
            spark_last_buckets: Vec::new(),

            last_conn_gen: 0,
            last_effective_state: ConnState::Connecting,
            down_since_ms: None,
            relaunch_offered: false,
            last_retry_sec: None,
            updating: false,
            relaunching: false,

            pause: PauseAllSnapshot::default(),
            pause_hydrated: false,
            pause_rev: 0,
            pause_retry_attempt: 0,
            pause_next_retry_ms: 0,

            events: EventsStatusSnapshot::default(),
            events_fetch_rev: 0,

            shares_map: BTreeMap::new(),
            shares_traffic: BTreeMap::new(),
            shares_edge_pending: None,
            shares_stopping_all: false,
            shares_stopping_id: None,
            shares_last_error: None,
            shares_last_tick_label: None,

            desktop: DesktopViewingSnapshot::default(),
            desktop_hydrated: false,

            ws_last_active_id: String::new(),
            ws_slide_dir: 0,
            ws_slide_seq: 0,
            ws_action_id: None,
            ws_renaming_id: None,
            ws_swipe_accum_x: 0.0,
            ws_swiped_this_drag: false,
        }
    }
}

thread_local! {
    static EXTRA: RefCell<ExtraStatusStore> = RefCell::new(ExtraStatusStore::default());
}

static SPARKLINE_SHAPE: OnceLock<LiveShape> = OnceLock::new();
static SPARKLINE_WIDTH: OnceLock<Live<f32>> = OnceLock::new();
static RATE_LIVE_TEXT: OnceLock<LiveText> = OnceLock::new();

/// Shared `LiveShape` for the Plucked-Cord sparkline so 60 Hz wave oscillations paint
/// directly without triggering `view()` commits (and never trip `scroll-commit-poll`).
pub(crate) fn sparkline_live_shape() -> &'static LiveShape {
    SPARKLINE_SHAPE.get_or_init(|| LiveShape::new(Shape::new()))
}

/// Shared `Live<f32>` width binding for the Plucked-Cord sparkline so spring recoil
/// reflows smoothly in-place without triggering `view()` commits.
pub(crate) fn sparkline_live_width() -> &'static Live<f32> {
    SPARKLINE_WIDTH.get_or_init(|| Live::new(SPARK_FULL_W))
}

/// Shared `LiveText` for the `ev/s` mono readout so 1 Hz bucket rolls update in place
/// without forcing a full-app `view()` commit.
pub(crate) fn rate_live_text() -> &'static LiveText {
    RATE_LIVE_TEXT.get_or_init(|| LiveText::new("0.0 ev/s"))
}

/// Sync the shared `LiveText` readout from `rate` (only writes when the formatted text changes).
pub(crate) fn sync_rate_live(rate: f32) {
    let label = format!("{} ev/s", format_rate(rate));
    rate_live_text().set(label);
}

fn populate_sparkline_shape(
    buf: Shape,
    buckets: &[u32],
    w: f32,
    snap_dir: i8,
    snap_age_s: f32,
    spark_color: Color,
) -> Shape {
    let h = SPARK_H;
    let (line_d, area_d) = spark_paths(buckets, w, h, snap_dir, snap_age_s);
    let area_grad = ShapeGradient::linear(
        [0.0, 0.0],
        [0.0, h],
        [
            (0.0, spark_color.alpha(0.26)),
            (1.0, spark_color.alpha(0.0)),
        ],
    );
    let stroke_style = StrokeStyle::new()
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round);
    buf.view_box(w, h)
        .fill_svg_gradient(&area_d, area_grad)
        .stroke_svg_styled(&line_d, 1.0, &stroke_style, spark_color)
}

/// Build a static sparkline `Shape` (used in headless mode for deterministic snapshots).
pub(crate) fn build_sparkline_shape(s: &State, w: f32, spark_color: Color) -> Shape {
    populate_sparkline_shape(
        Shape::new(),
        &s.status.buckets,
        w,
        s.status.spark_snap_dir,
        s.status.spark_snap_age_s,
        spark_color,
    )
}

/// Sync the live sparkline width and `LiveShape` from `bar::view` (skips rebuilding SVG
/// path strings on unrelated view commits when width, wave phase, color, and buckets match).
pub(crate) fn sync_sparkline_live(s: &State, w: f32, spark_color: Color) {
    let w_bits = w.to_bits();
    let dir = s.status.spark_snap_dir;
    let age_bits = s.status.spark_snap_age_s.to_bits();
    let needs_update = with_extra_mut(|ex| {
        let same = ex.spark_last_color == Some(spark_color)
            && ex.spark_last_w_bits == w_bits
            && ex.spark_last_dir == dir
            && ex.spark_last_age_bits == age_bits
            && ex.spark_last_buckets == s.status.buckets;
        if same {
            return false;
        }
        ex.spark_last_color = Some(spark_color);
        ex.spark_last_w_bits = w_bits;
        ex.spark_last_dir = dir;
        ex.spark_last_age_bits = age_bits;
        ex.spark_last_buckets.clear();
        ex.spark_last_buckets.extend_from_slice(&s.status.buckets);
        true
    });
    if !needs_update {
        return;
    }
    sparkline_live_width().set(w);
    sparkline_live_shape().update(|buf| {
        populate_sparkline_shape(
            buf,
            &s.status.buckets,
            w,
            dir,
            s.status.spark_snap_age_s,
            spark_color,
        )
    });
}

fn push_sparkline_live_from_poll(s: &State, w: f32) -> bool {
    let color = with_extra(|ex| ex.spark_last_color);
    let Some(spark_color) = color else {
        // Before the first `bar::view` supplies the resolved theme color, fall back to a commit.
        return false;
    };
    sync_sparkline_live(s, w, spark_color);
    true
}

#[inline]
fn wake_poll_soon() {
    if !rune::is_headless() {
        if let Some(w) = crate::bg::waker() {
            w();
        }
    }
}

#[inline]
fn with_extra<R>(f: impl FnOnce(&ExtraStatusStore) -> R) -> R {
    EXTRA.with(|cell| f(&cell.borrow()))
}

#[inline]
fn with_extra_mut<R>(f: impl FnOnce(&mut ExtraStatusStore) -> R) -> R {
    EXTRA.with(|cell| f(&mut cell.borrow_mut()))
}

/// Default auto-dismiss lifetime in milliseconds (`store/notices.ts:LIFETIME`).
pub fn default_lifetime_ms(kind: NoticeKind) -> Option<u64> {
    match kind {
        NoticeKind::Info => Some(4_000),
        NoticeKind::Done => Some(6_000),
        NoticeKind::Warn => Some(8_000),
        NoticeKind::Error => Some(8_000),
        NoticeKind::Progress => None,
    }
}

fn ensure_buckets_len(s: &mut State) {
    if s.status.buckets.len() != RATE_BUCKETS {
        let mut next = vec![0u32; RATE_BUCKETS];
        let keep = s.status.buckets.len().min(RATE_BUCKETS);
        let src_start = s.status.buckets.len() - keep;
        let dst_start = RATE_BUCKETS - keep;
        next[dst_start..].copy_from_slice(&s.status.buckets[src_start..]);
        s.status.buckets = next;
    }
}

fn kick_spark(s: &mut State, retract: bool) {
    let target = if retract { SPARK_COMPACT_W } else { SPARK_FULL_W };
    s.status.spark_snap_dir = if retract { -1 } else { 1 };
    s.status.spark_snap_age_s = 0.0;
    with_extra_mut(|ex| {
        ex.spark_target_w = target;
        ex.spark_vel = if retract { -640.0 } else { 120.0 };
        ex.spark_settled = false;
        ex.spark_had_notice = retract;
    });
    wake_poll_soon();
}

// ---------------------------------------------------------------------------
// Frozen seam entry points (`status/mod.rs`)
// ---------------------------------------------------------------------------

/// Boot-time hydration of status bar RPCs (`PauseAllGet`, `SessionsStatus`,
/// `DesktopStatus`, `ShareList`, `EventsReceiverStatus`, `EventsList`).
pub fn start(s: &mut State) {
    ensure_buckets_len(s);
    let now = wall_now_ms();
    if s.status.last_roll_ms == 0 {
        s.status.last_roll_ms = now;
    }
    let conn_gen = s.rpc.generation();
    with_extra_mut(|ex| {
        ex.last_conn_gen = conn_gen;
        ex.rate_initialized = true;
    });

    pause_all_refresh(s);
    desktop_viewing_refresh(s);
    shares_refresh(s);
    events_refresh(s);

    if s.rpc.supports_query(&["sessions_status"]) {
        s.rpc.call::<SessionsStatus>((), |_s, _res, _tx| {
            // Hydrates initial server status; future extensions can project live counts here.
        });
    }
}

/// Push a notice onto the status bar (`store/notices.ts:notify`).
///
/// Deduplicates identical `(kind, text, detail)` within `DEDUPE_MS`, caps history at
/// `HISTORY_CAP` (50), updates `s.status.current_notice`, sets default expiry when
/// `expires_ms` is `None` (except `Progress` / notices with `action_label`), and triggers
/// the Plucked-Cord retract snap (`spark_snap_dir = -1`).
pub fn push_notice(s: &mut State, mut notice: NoticeItem) {
    let now = wall_now_ms();
    if notice.created_ms == 0 {
        notice.created_ms = now;
    }
    if notice.id.is_empty() {
        let seq = with_extra_mut(|ex| {
            let id = ex.next_notice_seq;
            ex.next_notice_seq += 1;
            id
        });
        notice.id = format!("n-{seq}");
    }

    // Sticky notices (Progress or notices with an action button) stay until dismissed or
    // idle-timeout unless an explicit `expires_ms` was passed.
    let sticky = notice.kind == NoticeKind::Progress || notice.action_label.is_some();
    if notice.expires_ms.is_none() && !sticky {
        if let Some(life) = default_lifetime_ms(notice.kind) {
            notice.expires_ms = Some(notice.created_ms.saturating_add(life));
        }
    } else if notice.expires_ms.is_none() && notice.kind == NoticeKind::Progress {
        notice.expires_ms = Some(notice.created_ms.saturating_add(PROGRESS_IDLE_MS));
    }

    // Dedupe against top of history within DEDUPE_MS when id is not already updating an existing notice.
    if let Some(top) = s.status.notices.first_mut() {
        let same_id = top.id == notice.id;
        let same_payload = top.kind == notice.kind
            && top.text == notice.text
            && top.detail == notice.detail
            && now.saturating_sub(top.created_ms) < DEDUPE_MS;
        if same_id || same_payload {
            let keep_id = top.id.clone();
            notice.id = keep_id;
            let has_expiry = notice.expires_ms.is_some();
            *top = notice.clone();
            s.status.current_notice = Some(notice);
            s.status.held_notice = None;
            s.status.held_notice_until_ms = 0;
            with_extra_mut(|ex| {
                ex.dismissed_ids.remove(&top.id);
            });
            if has_expiry {
                wake_poll_soon();
            }
            return;
        }
    }

    // Update in-place if an existing notice shares this id (progress updates).
    let had_active = s.status.current_notice.is_some();
    if let Some(pos) = s.status.notices.iter().position(|n| n.id == notice.id) {
        s.status.notices[pos] = notice.clone();
    } else {
        s.status.notices.insert(0, notice.clone());
        if s.status.notices.len() > HISTORY_CAP {
            let removed = s.status.notices.split_off(HISTORY_CAP);
            with_extra_mut(|ex| {
                for r in removed {
                    ex.dismissed_ids.remove(&r.id);
                    ex.notice_actions.remove(&r.id);
                    ex.notice_cancels.remove(&r.id);
                }
            });
        }
    }

    let is_error = notice.kind == NoticeKind::Error;
    let is_history_open = s.status.active_popover == Some(StatusPopover::NoticeHistory);
    with_extra_mut(|ex| {
        ex.dismissed_ids.remove(&notice.id);
        if is_error && !is_history_open {
            ex.unread_errors = ex.unread_errors.saturating_add(1);
        }
        ex.notice_enter_seq = ex.notice_enter_seq.saturating_add(1);
        ex.last_notice_id = Some(notice.id.clone());
    });

    let has_expiry = notice.expires_ms.is_some();
    s.status.current_notice = Some(notice);
    s.status.held_notice = None;
    s.status.held_notice_until_ms = 0;

    if !had_active {
        kick_spark(s, true);
    } else if has_expiry {
        wake_poll_soon();
    }
}

/// Push a notice with optional primary action and cancel callbacks.
pub fn push_notice_with_actions(
    s: &mut State,
    notice: NoticeItem,
    on_action: Option<NoticeCallback>,
    on_cancel: Option<NoticeCallback>,
) -> String {
    push_notice(s, notice);
    let id = s
        .status
        .current_notice
        .as_ref()
        .map(|n| n.id.clone())
        .unwrap_or_default();
    if !id.is_empty() {
        with_extra_mut(|ex| {
            if let Some(cb) = on_action {
                ex.notice_actions.insert(id.clone(), cb);
            }
            if let Some(cb) = on_cancel {
                ex.notice_cancels.insert(id.clone(), cb);
            }
        });
    }
    id
}

/// Dismiss the notice matching `id`, holding it for 200 ms fade-out in `held_notice`
/// and triggering the Plucked-Cord stretch (`spark_snap_dir = +1`) when the slot empties
/// (`store/notices.ts:dismiss` + `StatusBar.tsx:FADE_HOLD_MS`).
pub fn dismiss_notice(s: &mut State, id: &str) {
    let now = wall_now_ms();
    let was_current = s
        .status
        .current_notice
        .as_ref()
        .is_some_and(|n| n.id == id);

    // Progress notices are removed from history on dismiss; non-progress stay in history
    // marked as dismissed (`store/notices.ts`).
    let is_progress = s
        .status
        .notices
        .iter()
        .find(|n| n.id == id)
        .is_some_and(|n| n.kind == NoticeKind::Progress);

    if is_progress {
        s.status.notices.retain(|n| n.id != id);
    }

    with_extra_mut(|ex| {
        ex.dismissed_ids.insert(id.to_owned());
        ex.notice_actions.remove(id);
        ex.notice_cancels.remove(id);
    });

    if was_current {
        let prev = s.status.current_notice.take();
        // Promote the next non-dismissed, non-expired notice if any exists.
        let next = next_active_notice(s, now);
        if let Some(n) = next {
            let has_expiry = n.expires_ms.is_some();
            s.status.current_notice = Some(n);
            s.status.held_notice = None;
            s.status.held_notice_until_ms = 0;
            if has_expiry {
                wake_poll_soon();
            }
        } else {
            s.status.held_notice = prev;
            s.status.held_notice_until_ms = now.saturating_add(FADE_HOLD_MS);
            kick_spark(s, false);
        }
    }
}

/// Find the newest notice in history that is neither dismissed nor expired.
fn next_active_notice(s: &State, now_ms: u64) -> Option<NoticeItem> {
    with_extra(|ex| {
        s.status
            .notices
            .iter()
            .find(|n| {
                !ex.dismissed_ids.contains(&n.id)
                    && n.expires_ms.is_none_or(|exp| now_ms < exp)
            })
            .cloned()
    })
}

/// Clear all notice history, unread errors, and active notice (`store/notices.ts:clearHistory`).
pub fn clear_notices(s: &mut State) {
    let had_active = s.status.current_notice.is_some();
    let prev = s.status.current_notice.take();
    s.status.notices.clear();
    with_extra_mut(|ex| {
        ex.unread_errors = 0;
        ex.dismissed_ids.clear();
        ex.notice_actions.clear();
        ex.notice_cancels.clear();
    });
    if had_active {
        let now = wall_now_ms();
        s.status.held_notice = prev;
        s.status.held_notice_until_ms = now.saturating_add(FADE_HOLD_MS);
        kick_spark(s, false);
    }
}

/// Mark unread errors as read (called when `NoticeHistory` opens).
pub fn mark_notices_read() {
    with_extra_mut(|ex| {
        ex.unread_errors = 0;
    });
}

/// Unread error count shown as the `● N` badge in `StatusBar`.
pub fn unread_error_count(s: &State) -> usize {
    let tracked = with_extra(|ex| ex.unread_errors);
    if tracked > 0 {
        return tracked;
    }
    // If a headless scene seeded `s.status.notices` directly without going through
    // `push_notice`, count error notices when history popover is closed.
    if rune::is_headless() && s.status.active_popover != Some(StatusPopover::NoticeHistory) {
        return s
            .status
            .notices
            .iter()
            .filter(|n| n.kind == NoticeKind::Error)
            .count();
    }
    0
}

/// Execute a notice's primary action callback (if registered) and dismiss it.
pub fn run_notice_action(s: &mut State, id: &str, tx: &mut Tx) {
    let cb = with_extra_mut(|ex| ex.notice_actions.remove(id));
    if let Some(f) = cb {
        f(s, tx);
    }
    dismiss_notice(s, id);
}

/// Execute a notice's cancel callback (if registered) and dismiss it.
pub fn run_notice_cancel(s: &mut State, id: &str, tx: &mut Tx) {
    let cb = with_extra_mut(|ex| ex.notice_cancels.remove(id));
    if let Some(f) = cb {
        f(s, tx);
    }
    dismiss_notice(s, id);
}

/// Returns `true` if a notice is still active (not dismissed and not expired).
pub fn is_notice_active(s: &State, id: &str) -> bool {
    if s.status.current_notice.as_ref().is_some_and(|n| n.id == id) {
        return true;
    }
    let now = wall_now_ms();
    with_extra(|ex| {
        if ex.dismissed_ids.contains(id) {
            return false;
        }
        s.status
            .notices
            .iter()
            .find(|n| n.id == id)
            .is_some_and(|n| n.expires_ms.is_none_or(|exp| now < exp))
    })
}

/// Current notice filter in `NoticeHistory`.
pub fn notice_filter() -> NoticeFilter {
    with_extra(|ex| ex.notice_filter)
}

/// Update notice filter in `NoticeHistory`.
pub fn set_notice_filter(filter: NoticeFilter) {
    with_extra_mut(|ex| {
        ex.notice_filter = filter;
    });
}

/// Sequence counter incremented on every new notice arrival (used to key enter transitions).
pub fn notice_enter_seq() -> u64 {
    with_extra(|ex| ex.notice_enter_seq)
}

/// Current animated width of the Plucked-Cord sparkline (`46.0..=184.0`).
pub fn spark_width(s: &State) -> f32 {
    let has_notice = s.status.current_notice.is_some();
    if rune::is_headless() {
        return if has_notice {
            SPARK_COMPACT_W
        } else {
            SPARK_FULL_W
        };
    }
    with_extra(|ex| {
        if ex.spark_settled {
            if has_notice {
                SPARK_COMPACT_W
            } else {
                SPARK_FULL_W
            }
        } else {
            ex.spark_w.clamp(24.0, SPARK_FULL_W + 16.0)
        }
    })
}

/// Process every incoming wire event:
/// - Always bumps the open-second event-rate bucket & updates `s.status.last_rx_ms`.
/// - Reduces `PauseAllChanged`, `DesktopViewingChanged`, `ShareChanged`, `ShareTraffic`,
///   `ShareStatus`, `UpdateProgress`, `UpdateReady`, `StreamControl::Lagged`, and
///   webhook receiver events (`events.received` / `events.changed` / `events.receiver`).
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    let now = wall_now_ms();
    ensure_buckets_len(s);

    // Every incoming frame counts toward the 5 s liveness grace and 1 s event-rate ring.
    s.status.last_rx_ms = now;
    with_extra_mut(|ex| {
        ex.open_count = ex.open_count.saturating_add(1);
    });
    if !rune::is_headless() {
        let rem_ms = 1_000u64
            .saturating_sub(now.saturating_sub(s.status.last_roll_ms))
            .max(50);
        tx.wake_after_key(
            crate::bg::wake_keys::STATUS_RATE_ROLL,
            Duration::from_millis(rem_ms),
        );
    }

    match ev {
        Event::AgentEvents(AgentEvent::PauseAllChanged {
            paused,
            set_by,
            since_ms,
        }) => {
            s.status.pause_all = *paused;
            with_extra_mut(|ex| {
                ex.pause_rev = ex.pause_rev.wrapping_add(1);
                ex.pause_hydrated = true;
                ex.pause.paused = *paused;
                ex.pause.set_by = set_by.clone();
                ex.pause.since_ms = *since_ms;
                ex.pause.pending = false;
                ex.pause.error = None;
                ex.pause.unknown = false;
                ex.pause.retrying = false;
                ex.pause.missing = false;
                ex.pause_retry_attempt = 0;
                ex.pause_next_retry_ms = 0;
            });
        }

        Event::ComputerDesktopViewing(DesktopViewingEvent::DesktopViewingChanged {
            active_viewers,
            displays,
        }) => {
            apply_desktop_viewing(s, *active_viewers, displays.clone());
        }

        Event::ShareChanged(sc) => {
            let share = sc.share.clone();
            let has_expiry = share.state != ShareState::Stopped && share.expires_ms.is_some();
            let active_count = with_extra_mut(|ex| {
                if share.state == ShareState::Stopped {
                    ex.shares_map.remove(&share.id);
                    ex.shares_traffic.remove(&share.id);
                } else {
                    ex.shares_map.insert(share.id.clone(), share);
                }
                ex.shares_map
                    .values()
                    .filter(|sh| is_active_share(sh))
                    .count()
            });
            s.status.active_public_shares = active_count;
            if has_expiry && !rune::is_headless() {
                tx.wake_after_key(
                    crate::bg::wake_keys::STATUS_NOTICE,
                    Duration::from_secs(1),
                );
            }
            // Receiver shares also drive the Events chip; refresh receiver status.
            if matches!(sc.share.source, crate::wire::types::ShareSource::Receiver) {
                events_refresh(s);
            }
        }

        Event::ShareTraffic(st) => {
            with_extra_mut(|ex| {
                ex.shares_traffic.insert(
                    st.id.clone(),
                    ShareTrafficCounters {
                        requests: st.requests,
                        visitors: st.visitors,
                        last_ms: st.last_ms,
                    },
                );
            });
        }

        Event::ShareStatus(st) => {
            if matches!(st.state, EdgeState::Attached) {
                with_extra_mut(|ex| {
                    ex.shares_edge_pending = None;
                });
                shares_refresh(s);
            }
        }

        Event::UpdateProgress(up) => {
            let active = matches!(
                up.phase,
                UpdatePhase::Checking
                    | UpdatePhase::Downloading
                    | UpdatePhase::Verifying
                    | UpdatePhase::Installing
                    | UpdatePhase::Restarting
            );
            with_extra_mut(|ex| {
                ex.updating = active;
            });
        }

        Event::UpdateReady(_) => {
            with_extra_mut(|ex| {
                ex.updating = false;
            });
        }

        Event::RpcStream(StreamControl::Lagged { .. }) => {
            pause_all_refresh(s);
            desktop_viewing_refresh(s);
            shares_refresh(s);
            events_refresh(s);
        }

        // Forward-compatible webhook events (`events.received`, `events.changed`, `events.receiver`)
        // until typed variants are generated into `Event`.
        Event::Unknown(val) => {
            let topic = val
                .get("topic")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let ev_type = val
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let is_received = topic.starts_with("events.received")
                || ev_type.eq_ignore_ascii_case("EventReceived")
                || ev_type.eq_ignore_ascii_case("WebhookReceived");
            let is_events_meta = topic.starts_with("events.changed")
                || topic.starts_with("events.receiver")
                || ev_type.eq_ignore_ascii_case("EndpointChanged")
                || ev_type.eq_ignore_ascii_case("ReceiverChanged");
            if is_received {
                trigger_events_blip(s, now);
                if !rune::is_headless() {
                    tx.wake_after_key(
                        crate::bg::wake_keys::STATUS_NOTICE,
                        Duration::from_millis(EVENTS_BLIP_MS),
                    );
                }
                events_refresh(s);
            } else if is_events_meta {
                events_refresh(s);
            }
        }

        _ => {}
    }
}

/// Frame poll driving notice expiry, 200 ms fade hold, Plucked-Cord spring physics,
/// 1 s event-rate roll, reconnect countdown, 10 s down Relaunch offer, pause-all retry,
/// and 1.8 s events-blip expiry.
///
/// Arms keyed wakes (`STATUS_NOTICE`, `STATUS_RECONNECT`, `STATUS_RATE_ROLL`, `STATUS_SPARK`)
/// only while their respective timers/animations are active, cancels them on settle, and
/// returns `false` when completely idle (and on pure sparkline live-shape frames) so idle
/// windows consume 0% CPU and scrolling never sees unnecessary view commits.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    if rune::is_headless() {
        return false;
    }

    ensure_buckets_len(s);
    let now_ms = wall_now_ms();
    let mut dirty = false;

    // 1. Sync latest RPC rx timestamp for the 5 s liveness grace window.
    if let Some(rpc_rx) = s.rpc.last_rx_ms() {
        if rpc_rx > s.status.last_rx_ms {
            s.status.last_rx_ms = rpc_rx;
        }
    }

    // 2. Re-hydrate stores when the RPC socket reconnects (generation changes).
    let conn_gen = s.rpc.generation();
    let gen_changed = with_extra_mut(|ex| {
        if ex.last_conn_gen != conn_gen {
            ex.last_conn_gen = conn_gen;
            true
        } else {
            false
        }
    });
    if gen_changed && s.conn == ConnState::Open {
        pause_all_refresh(s);
        desktop_viewing_refresh(s);
        shares_refresh(s);
        events_refresh(s);
        dirty = true;
    }

    // 3. Track live_state transitions, reconnect countdown ticks, and 10 s Relaunch threshold.
    let eff = live_state(s.conn, s.status.last_rx_ms, now_ms);
    let retry = s.rpc.retry();
    let retry_sec = if is_down(eff) {
        seconds_until(retry.at_ms, now_ms)
    } else {
        None
    };
    let conn_dirty = with_extra_mut(|ex| {
        let mut changed = false;
        if ex.last_effective_state != eff {
            ex.last_effective_state = eff;
            changed = true;
            if is_down(eff) {
                if ex.down_since_ms.is_none() {
                    ex.down_since_ms = Some(now_ms);
                }
            } else {
                ex.down_since_ms = None;
                ex.relaunch_offered = false;
                ex.relaunching = false;
            }
        }
        if ex.last_retry_sec != retry_sec {
            ex.last_retry_sec = retry_sec;
            changed = true;
        }
        if is_down(eff) {
            if let Some(since) = ex.down_since_ms {
                let offer = now_ms.saturating_sub(since) >= RELAUNCH_AFTER_MS;
                if offer != ex.relaunch_offered {
                    ex.relaunch_offered = offer;
                    changed = true;
                }
            }
        }
        changed
    });
    if conn_dirty {
        dirty = true;
    }

    // 4. Notice expiry & 200 ms fade-out hold.
    if s.status.held_notice.is_some()
        && s.status.held_notice_until_ms > 0
        && now_ms >= s.status.held_notice_until_ms
    {
        s.status.held_notice = None;
        s.status.held_notice_until_ms = 0;
        dirty = true;
    }

    if let Some(cur) = s.status.current_notice.clone() {
        if cur.expires_ms.is_some_and(|exp| now_ms >= exp) {
            dismiss_notice(s, &cur.id);
            dirty = true;
        }
    }

    // 5. Plucked-Cord sparkline spring + transverse wave (`StatusBar.tsx:317-344`).
    // Updates the shared `LiveShape` + `Live<f32>` width directly so 60 Hz wave oscillations
    // never force a full `view()` commit during scroll.
    let has_notice = s.status.current_notice.is_some();
    let (spark_stepped, spark_still_active, spark_w_now) = with_extra_mut(|ex| {
        if ex.spark_had_notice != has_notice {
            ex.spark_had_notice = has_notice;
            ex.spark_target_w = if has_notice {
                SPARK_COMPACT_W
            } else {
                SPARK_FULL_W
            };
            ex.spark_vel = if has_notice { -640.0 } else { 120.0 };
            ex.spark_settled = false;
            s.status.spark_snap_dir = if has_notice { -1 } else { 1 };
            s.status.spark_snap_age_s = 0.0;
        }

        let energy = spark_energy(s.status.spark_snap_dir, s.status.spark_snap_age_s);
        let active = !ex.spark_settled || energy > SPARK_ENERGY_EPS || s.status.spark_snap_dir != 0;
        if !active {
            ex.spark_last_now_s = None;
            return (false, false, ex.spark_w.clamp(24.0, SPARK_FULL_W + 16.0));
        }

        let dt = ex
            .spark_last_now_s
            .map(|prev| ((now - prev) as f32).clamp(0.001, 0.05))
            .unwrap_or(1.0 / 60.0);
        ex.spark_last_now_s = Some(now);

        let retracting = ex.spark_target_w < SPARK_FULL_W;
        let stiffness = if retracting { 300.0_f32 } else { 115.0_f32 };
        let damping = if retracting { 16.0_f32 } else { 18.0_f32 };
        let force = (ex.spark_target_w - ex.spark_w) * stiffness;
        ex.spark_vel = (ex.spark_vel + force * dt) * (-damping * dt).exp();
        ex.spark_w = (ex.spark_w + ex.spark_vel * dt).max(24.0);
        s.status.spark_snap_age_s += dt;

        let new_energy = spark_energy(s.status.spark_snap_dir, s.status.spark_snap_age_s);
        let settled = (ex.spark_target_w - ex.spark_w).abs() < 0.25
            && ex.spark_vel.abs() < 0.8
            && new_energy <= SPARK_ENERGY_EPS;
        if settled {
            ex.spark_w = ex.spark_target_w;
            ex.spark_vel = 0.0;
            ex.spark_settled = true;
            ex.spark_last_now_s = None;
            s.status.spark_snap_dir = 0;
            s.status.spark_snap_age_s = 0.0;
        }
        (true, !settled, ex.spark_w.clamp(24.0, SPARK_FULL_W + 16.0))
    });
    if spark_stepped {
        if !push_sparkline_live_from_poll(s, spark_w_now) {
            dirty = true;
        }
    }
    if spark_still_active {
        tx.wake_after_key(crate::bg::wake_keys::STATUS_SPARK, Duration::from_millis(16));
    } else {
        tx.cancel_wake(crate::bg::wake_keys::STATUS_SPARK);
    }

    // 6. 1-second event-rate bucket roll.
    // Silence-on-silence (open_count == 0 && all buckets == 0) does NOT mark dirty so
    // an idle window consumes 0% CPU.
    if s.status.last_roll_ms == 0 {
        s.status.last_roll_ms = now_ms;
    } else if now_ms.saturating_sub(s.status.last_roll_ms) >= 1_000 {
        let elapsed_secs = ((now_ms - s.status.last_roll_ms) / 1_000).min(RATE_BUCKETS as u64) as usize;
        let open = with_extra_mut(|ex| {
            let c = ex.open_count;
            ex.open_count = 0;
            c
        });
        let had_nonzero = s.status.buckets.iter().any(|&b| b > 0);
        s.status.last_roll_ms = now_ms;

        if open > 0 || had_nonzero {
            let old_active = event_rate(&s.status.buckets) > 0.0;
            if elapsed_secs >= RATE_BUCKETS {
                s.status.buckets.fill(0);
                s.status.buckets[RATE_BUCKETS - 1] = open;
            } else {
                s.status.buckets.rotate_left(elapsed_secs);
                let tail_start = RATE_BUCKETS - elapsed_secs;
                for b in &mut s.status.buckets[tail_start..] {
                    *b = 0;
                }
                s.status.buckets[RATE_BUCKETS - 1] = open;
            }
            let new_rate = event_rate(&s.status.buckets);
            let new_active = new_rate > 0.0;
            sync_rate_live(new_rate);
            let live_ok = push_sparkline_live_from_poll(s, spark_w_now);
            if !live_ok || old_active != new_active {
                dirty = true;
            }
        }
    }

    // 7. Events blip ring expiry (1.8 s).
    if s.status.events_blip_until_ms > 0 && now_ms >= s.status.events_blip_until_ms {
        s.status.events_blip_until_ms = 0;
        dirty = true;
    }

    // 8. Pause-all backoff retry timer.
    let fire_pause_retry = with_extra_mut(|ex| {
        if ex.pause_next_retry_ms > 0 && now_ms >= ex.pause_next_retry_ms {
            ex.pause_next_retry_ms = 0;
            true
        } else {
            false
        }
    });
    if fire_pause_retry {
        pause_all_refresh(s);
        dirty = true;
    }

    // 9. Public share expiry countdown tick (only marks dirty when rendered minute/danger changes).
    let (share_tick_dirty, share_soonest_exp) = with_extra_mut(|ex| {
        if ex.shares_map.is_empty() {
            ex.shares_last_tick_label = None;
            return (false, None);
        }
        let shares: Vec<Share> = ex.shares_map.values().cloned().collect();
        let soonest = soonest_expiry_ms(&shares);
        let next = soonest.map(|ms| {
            (
                pill_time_left(ms, now_ms),
                crate::status::model::is_in_danger_window(Some(ms), now_ms),
            )
        });
        let changed = if ex.shares_last_tick_label != next {
            ex.shares_last_tick_label = next;
            true
        } else {
            false
        };
        (changed, soonest)
    });
    if share_tick_dirty {
        dirty = true;
    }

    // 10. Arm/cancel keyed wakes so idle windows perform 0 polling work.
    let (open_count_now, pause_retry_ms) = with_extra(|ex| (ex.open_count, ex.pause_next_retry_ms));

    // STATUS_RECONNECT: down countdown, liveness grace expiry, or pause-all backoff retry.
    if is_down(eff) {
        tx.wake_after_key(crate::bg::wake_keys::STATUS_RECONNECT, Duration::from_secs(1));
    } else if is_down(s.conn) {
        let rem_grace = LIVE_MS
            .saturating_sub(now_ms.saturating_sub(s.status.last_rx_ms))
            .max(50);
        tx.wake_after_key(
            crate::bg::wake_keys::STATUS_RECONNECT,
            Duration::from_millis(rem_grace),
        );
    } else if pause_retry_ms > 0 {
        let rem = pause_retry_ms.saturating_sub(now_ms).max(50);
        tx.wake_after_key(
            crate::bg::wake_keys::STATUS_RECONNECT,
            Duration::from_millis(rem),
        );
    } else {
        tx.cancel_wake(crate::bg::wake_keys::STATUS_RECONNECT);
    }

    // STATUS_NOTICE: earliest active deadline among held fade-out, notice expiry,
    // events-blip ring, and public-share expiry countdown.
    let mut notice_wake_ms: Option<u64> = None;
    let mut push_wake = |delay_ms: u64| {
        notice_wake_ms = Some(match notice_wake_ms {
            Some(cur) => cur.min(delay_ms),
            None => delay_ms,
        });
    };
    if s.status.held_notice.is_some() && s.status.held_notice_until_ms > 0 {
        push_wake(s.status.held_notice_until_ms.saturating_sub(now_ms).max(16));
    }
    if let Some(exp) = s.status.current_notice.as_ref().and_then(|n| n.expires_ms) {
        push_wake(exp.saturating_sub(now_ms).max(16));
    }
    if s.status.events_blip_until_ms > 0 {
        push_wake(s.status.events_blip_until_ms.saturating_sub(now_ms).max(16));
    }
    if let Some(exp) = share_soonest_exp {
        let rem = exp.saturating_sub(now_ms);
        push_wake(if rem <= 120_000 { 1_000 } else { 30_000 });
    }
    if let Some(delay_ms) = notice_wake_ms {
        tx.wake_after_key(
            crate::bg::wake_keys::STATUS_NOTICE,
            Duration::from_millis(delay_ms),
        );
    } else {
        tx.cancel_wake(crate::bg::wake_keys::STATUS_NOTICE);
    }

    // STATUS_RATE_ROLL: 1 s bucket roll ONLY while any bucket or open_count is non-zero.
    let rate_active = open_count_now > 0 || s.status.buckets.iter().any(|&b| b > 0);
    if rate_active {
        let rem_ms = 1_000u64
            .saturating_sub(now_ms.saturating_sub(s.status.last_roll_ms))
            .max(50);
        tx.wake_after_key(
            crate::bg::wake_keys::STATUS_RATE_ROLL,
            Duration::from_millis(rem_ms),
        );
    } else {
        tx.cancel_wake(crate::bg::wake_keys::STATUS_RATE_ROLL);
    }

    dirty
}

// ---------------------------------------------------------------------------
// Connection / Relaunch helpers
// ---------------------------------------------------------------------------

/// True when the engine has been disconnected for at least `RELAUNCH_AFTER_MS` (10 s).
pub fn should_offer_relaunch(s: &State) -> bool {
    let now_ms = wall_now_ms();
    let eff = live_state(s.conn, s.status.last_rx_ms, now_ms);
    if !is_down(eff) {
        return false;
    }
    with_extra(|ex| {
        ex.relaunch_offered
            || ex
                .down_since_ms
                .is_some_and(|since| now_ms.saturating_sub(since) >= RELAUNCH_AFTER_MS)
    })
}

/// True while an engine self-update is in progress.
pub fn is_updating() -> bool {
    with_extra(|ex| ex.updating)
}

/// True while a relaunch request is in flight.
pub fn is_relaunching() -> bool {
    with_extra(|ex| ex.relaunching)
}

/// Trigger reconnect retry and spawn a local `theuth` daemon when the engine has been down
/// (`relaunchEngine()` in `store/relaunch.ts` / `crates/desktop/src/launch.rs`).
pub fn request_relaunch(s: &mut State) {
    with_extra_mut(|ex| {
        ex.relaunching = true;
    });
    if !rune::is_headless() {
        crate::bg::spawn("theuth-relaunch", || {
            // Look for a sibling `theuth` binary next to our executable, else fall back to `theuth` on PATH.
            let bin = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("theuth")))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| std::path::PathBuf::from("theuth"));
            let _ = std::process::Command::new(bin)
                .arg("daemon")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        });
    }
    s.rpc.retry_now();
    push_notice(
        s,
        NoticeItem {
            id: "status/relaunch".to_string(),
            kind: NoticeKind::Info,
            text: "Relaunching engine…".to_string(),
            detail: None,
            created_ms: wall_now_ms(),
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
    );
}

// ---------------------------------------------------------------------------
// Popover coordination
// ---------------------------------------------------------------------------

/// Close all status-bar popovers (both `StatusPopover` and right-side pill popovers).
pub fn close_all_status_popovers(s: &mut State) {
    s.status.active_popover = None;
    for key in RIGHT_PILL_POPOVERS {
        s.ui.close(key);
    }
    with_extra_mut(|ex| {
        ex.ws_action_id = None;
        ex.ws_renaming_id = None;
    });
}

/// Open a `StatusPopover`, closing any conflicting status-bar popovers.
pub fn open_popover(s: &mut State, pop: StatusPopover) {
    for key in RIGHT_PILL_POPOVERS {
        s.ui.close(key);
    }
    s.status.active_popover = Some(pop);
    if pop == StatusPopover::NoticeHistory {
        mark_notices_read();
    }
}

/// Toggle a `StatusPopover`.
pub fn toggle_popover(s: &mut State, pop: StatusPopover) {
    if s.status.active_popover == Some(pop) {
        close_all_status_popovers(s);
    } else {
        open_popover(s, pop);
    }
}

/// Toggle one of the right-side pill popovers (`POPOVER_DESKTOP_VIEWING`, `POPOVER_PUBLIC_SHARES`, `POPOVER_EVENTS`).
pub fn toggle_pill_popover(s: &mut State, key: &'static str) {
    let was_open = s.ui.is_open(key);
    close_all_status_popovers(s);
    if !was_open {
        s.ui.open(key);
    }
}

// ---------------------------------------------------------------------------
// Pause-All store (`store/pause-all.ts`)
// ---------------------------------------------------------------------------

/// Read the current `PauseAllSnapshot`, keeping `paused` synchronized with `s.status.pause_all`
/// so headless scenes mutating `s.status.pause_all` directly render accurately.
pub fn pause_all_snapshot(s: &State) -> PauseAllSnapshot {
    with_extra(|ex| {
        let mut snap = ex.pause.clone();
        if !ex.pause_hydrated || rune::is_headless() {
            snap.paused = s.status.pause_all;
        }
        snap
    })
}

/// Clear the inline `PauseAll` error message.
pub fn pause_all_clear_error() {
    with_extra_mut(|ex| {
        ex.pause.error = None;
    });
}

/// Fetch `pause_all_get` from the engine with rev guard and backoff retry (`store/pause-all.ts:refresh`).
pub fn pause_all_refresh(s: &mut State) {
    if !s.rpc.supports_query(&["pause_all_get"]) {
        return;
    }
    let my_rev = with_extra_mut(|ex| {
        ex.pause_rev = ex.pause_rev.wrapping_add(1);
        ex.pause_next_retry_ms = 0;
        ex.pause_rev
    });
    s.rpc.call::<PauseAllGet>((), move |s, res, tx| {
        let stale = with_extra(|ex| ex.pause_rev != my_rev);
        if stale {
            return;
        }
        match res {
            Ok(val) => {
                s.status.pause_all = val.paused;
                with_extra_mut(|ex| {
                    ex.pause_hydrated = true;
                    ex.pause.paused = val.paused;
                    ex.pause.set_by = val.set_by;
                    ex.pause.since_ms = val.since_ms;
                    ex.pause.unknown = false;
                    ex.pause.retrying = false;
                    ex.pause.missing = false;
                    ex.pause.error = None;
                    ex.pause_retry_attempt = 0;
                    ex.pause_next_retry_ms = 0;
                });
            }
            Err(err) => {
                if err.code == METHOD_NOT_FOUND_CODE {
                    with_extra_mut(|ex| {
                        ex.pause_hydrated = true;
                        ex.pause.missing = true;
                        ex.pause.unknown = false;
                        ex.pause.retrying = false;
                        ex.pause.error = None;
                    });
                    return;
                }
                let now = wall_now_ms();
                let scheduled_delay = with_extra_mut(|ex| {
                    ex.pause_hydrated = true;
                    ex.pause.unknown = true;
                    if ex.pause_retry_attempt < PAUSE_RETRY_MS.len() {
                        let delay = PAUSE_RETRY_MS[ex.pause_retry_attempt];
                        ex.pause_retry_attempt += 1;
                        ex.pause.retrying = true;
                        ex.pause_next_retry_ms = now.saturating_add(delay);
                        Some(delay)
                    } else {
                        ex.pause.retrying = false;
                        ex.pause_next_retry_ms = 0;
                        None
                    }
                });
                if let Some(delay) = scheduled_delay
                    && !rune::is_headless()
                {
                    tx.wake_after_key(
                        crate::bg::wake_keys::STATUS_RECONNECT,
                        Duration::from_millis(delay),
                    );
                }
            }
        }
    });
}

/// Manual retry from the `Pause state unknown` popover (`store/pause-all.ts:retry`).
pub fn pause_all_retry(s: &mut State) {
    with_extra_mut(|ex| {
        ex.pause_retry_attempt = 0;
        ex.pause.retrying = true;
        ex.pause.error = None;
    });
    pause_all_refresh(s);
}

/// Flip the global pause-all switch via `pause_all_set` (`store/pause-all.ts:set`).
pub fn pause_all_set(s: &mut State, paused: bool) {
    let already_pending = with_extra(|ex| ex.pause.pending);
    if already_pending {
        return;
    }
    if !s.rpc.supports_query(&["pause_all_set"]) {
        // Offline / headless fallback: toggle local state cleanly.
        s.status.pause_all = paused;
        with_extra_mut(|ex| {
            ex.pause_hydrated = true;
            ex.pause.paused = paused;
            ex.pause.since_ms = if paused { Some(wall_now_ms()) } else { None };
            ex.pause.error = None;
        });
        if paused {
            close_all_status_popovers(s);
        }
        return;
    }

    let my_rev = with_extra_mut(|ex| {
        ex.pause_rev = ex.pause_rev.wrapping_add(1);
        ex.pause.pending = true;
        ex.pause.error = None;
        ex.pause_rev
    });

    s.rpc.call::<PauseAllSet>((paused,), move |s, res, _tx| {
        let stale = with_extra(|ex| ex.pause_rev != my_rev);
        if stale {
            return;
        }
        match res {
            Ok(val) => {
                s.status.pause_all = val.paused;
                with_extra_mut(|ex| {
                    ex.pause_hydrated = true;
                    ex.pause.paused = val.paused;
                    ex.pause.set_by = val.set_by;
                    ex.pause.since_ms = val.since_ms;
                    ex.pause.pending = false;
                    ex.pause.error = None;
                    ex.pause.unknown = false;
                    ex.pause.retrying = false;
                    ex.pause.missing = false;
                    ex.pause_retry_attempt = 0;
                    ex.pause_next_retry_ms = 0;
                });
                if s.status.active_popover == Some(StatusPopover::PauseAll) {
                    s.status.active_popover = None;
                }
            }
            Err(err) => {
                with_extra_mut(|ex| {
                    ex.pause.pending = false;
                    ex.pause.error = Some(err.message);
                });
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Desktop Viewing store (`store/desktop-viewing.ts`)
// ---------------------------------------------------------------------------

fn apply_desktop_viewing(s: &mut State, active_viewers: u32, displays: Vec<String>) {
    with_extra_mut(|ex| {
        ex.desktop_hydrated = true;
        ex.desktop.active_viewers = active_viewers;
        ex.desktop.displays = displays.clone();
        if active_viewers == 0 {
            ex.desktop.stopping = false;
            ex.desktop.error = None;
        }
    });
    if active_viewers == 0 {
        s.status.desktop_viewing = None;
        s.ui.close(POPOVER_DESKTOP_VIEWING);
    } else {
        let label = if displays.is_empty() {
            "Desktop".to_string()
        } else {
            displays
                .iter()
                .map(|d| crate::status::model::format_display_label(d))
                .collect::<Vec<_>>()
                .join(", ")
        };
        s.status.desktop_viewing = Some(DesktopViewingInfo {
            session_id: String::new(),
            label,
            interactive: false,
        });
    }
}

/// Read `DesktopViewingSnapshot`, honoring direct `s.status.desktop_viewing` seeding in scenes.
pub fn desktop_viewing_snapshot(s: &State) -> DesktopViewingSnapshot {
    with_extra(|ex| {
        if ex.desktop_hydrated && ex.desktop.active_viewers > 0 {
            return ex.desktop.clone();
        }
        if let Some(info) = &s.status.desktop_viewing {
            return DesktopViewingSnapshot {
                active_viewers: 1,
                displays: if info.label.is_empty() {
                    vec!["display-1".to_string()]
                } else {
                    vec![info.label.clone()]
                },
                stopping: ex.desktop.stopping,
                error: ex.desktop.error.clone(),
            };
        }
        ex.desktop.clone()
    })
}

/// Hydrate desktop viewing status via `desktop_status`.
pub fn desktop_viewing_refresh(s: &mut State) {
    if !s.rpc.supports_query(&["desktop_status"]) {
        return;
    }
    s.rpc.call::<DesktopStatus>((None, Some(false)), |s, res, _tx| {
        if let Ok(st) = res {
            let displays: Vec<String> = st.displays.into_iter().map(|d| d.id).collect();
            apply_desktop_viewing(s, st.viewing_count, displays);
        }
    });
}

/// Stop all active desktop viewing streams (`desktop_stop_viewing`).
pub fn desktop_viewing_stop(s: &mut State) {
    with_extra_mut(|ex| {
        ex.desktop.stopping = true;
        ex.desktop.error = None;
    });
    if !s.rpc.supports_query(&["desktop_stop_viewing"]) {
        apply_desktop_viewing(s, 0, Vec::new());
        return;
    }
    s.rpc.call::<DesktopStopViewing>((), |s, res, _tx| match res {
        Ok(_) => {
            apply_desktop_viewing(s, 0, Vec::new());
        }
        Err(err) => {
            with_extra_mut(|ex| {
                ex.desktop.stopping = false;
                ex.desktop.error = Some(err.message);
            });
        }
    });
}

// ---------------------------------------------------------------------------
// Public Shares store (`store/public-shares.ts`)
// ---------------------------------------------------------------------------

/// Read `PublicSharesSnapshot`.
pub fn public_shares_snapshot() -> PublicSharesSnapshot {
    with_extra(|ex| {
        let mut shares: Vec<Share> = ex.shares_map.values().cloned().collect();
        shares.sort_by(|a, b| b.created_ms.cmp(&a.created_ms));
        PublicSharesSnapshot {
            shares,
            traffic: ex.shares_traffic.clone(),
            edge_pending: ex.shares_edge_pending.clone(),
            stopping_all: ex.shares_stopping_all,
            stopping_id: ex.shares_stopping_id.clone(),
            last_error: ex.shares_last_error.clone(),
        }
    })
}

/// Fetch `share_list` from the engine.
pub fn shares_refresh(s: &mut State) {
    if !s.rpc.supports_query(&["share_list"]) {
        return;
    }
    s.rpc.call::<ShareList>((), |s, res, tx| {
        if let Ok(list) = res {
            let (active_count, has_expiry) = with_extra_mut(|ex| {
                ex.shares_map.clear();
                let mut any_exp = false;
                for sh in list {
                    if is_active_share(&sh) {
                        if sh.expires_ms.is_some() {
                            any_exp = true;
                        }
                        ex.shares_map.insert(sh.id.clone(), sh);
                    }
                }
                (ex.shares_map.len(), any_exp)
            });
            s.status.active_public_shares = active_count;
            if has_expiry && !rune::is_headless() {
                tx.wake_after_key(
                    crate::bg::wake_keys::STATUS_NOTICE,
                    Duration::from_secs(1),
                );
            }
        }
    });
}

/// Stop a single share via `share_stop(id)`.
pub fn share_stop_one(s: &mut State, id: String) {
    with_extra_mut(|ex| {
        ex.shares_stopping_id = Some(id.clone());
        ex.shares_last_error = None;
    });
    if !s.rpc.supports_query(&["share_stop"]) {
        let count = with_extra_mut(|ex| {
            ex.shares_map.remove(&id);
            ex.shares_traffic.remove(&id);
            ex.shares_stopping_id = None;
            ex.shares_map.len()
        });
        s.status.active_public_shares = count;
        return;
    }
    let id_cb = id.clone();
    s.rpc.call::<ShareStop>((id,), move |s, res, _tx| match res {
        Ok(stopped) => {
            let count = with_extra_mut(|ex| {
                ex.shares_map.remove(&id_cb);
                ex.shares_traffic.remove(&id_cb);
                ex.shares_stopping_id = None;
                if stopped.edge_pending.is_some() {
                    ex.shares_edge_pending = stopped.edge_pending;
                }
                ex.shares_map.len()
            });
            s.status.active_public_shares = count;
        }
        Err(err) => {
            with_extra_mut(|ex| {
                ex.shares_stopping_id = None;
                ex.shares_last_error = Some(err.message);
            });
        }
    });
}

/// Stop every active public share (`share_stop("all")`).
pub fn share_stop_all(s: &mut State) {
    with_extra_mut(|ex| {
        ex.shares_stopping_all = true;
        ex.shares_last_error = None;
    });
    if !s.rpc.supports_query(&["share_stop"]) {
        with_extra_mut(|ex| {
            ex.shares_map.clear();
            ex.shares_traffic.clear();
            ex.shares_stopping_all = false;
        });
        s.status.active_public_shares = 0;
        s.ui.close(POPOVER_PUBLIC_SHARES);
        return;
    }
    s.rpc
        .call::<ShareStop>(("all".to_string(),), |s, res, _tx| match res {
            Ok(stopped) => {
                with_extra_mut(|ex| {
                    ex.shares_map.clear();
                    ex.shares_traffic.clear();
                    ex.shares_stopping_all = false;
                    ex.shares_edge_pending = stopped.edge_pending;
                });
                s.status.active_public_shares = 0;
                s.ui.close(POPOVER_PUBLIC_SHARES);
            }
            Err(err) => {
                with_extra_mut(|ex| {
                    ex.shares_stopping_all = false;
                    ex.shares_last_error = Some(err.message);
                });
            }
        });
}

// ---------------------------------------------------------------------------
// Events / Webhook Receiver store (`store/events-status.ts`)
// ---------------------------------------------------------------------------

/// Trigger the 1.8 s Events chip blip ring (`store/events-status.ts`).
pub fn trigger_events_blip(s: &mut State, now_ms: u64) {
    s.status.events_blip_until_ms = now_ms.saturating_add(EVENTS_BLIP_MS);
    with_extra_mut(|ex| {
        ex.events.blip_seq = ex.events.blip_seq.wrapping_add(1);
    });
}

/// True when the Events chip blip ring is currently active.
pub fn is_events_blipping(s: &State) -> bool {
    if s.status.events_blip_until_ms == 0 {
        return false;
    }
    if rune::is_headless() {
        return true;
    }
    wall_now_ms() < s.status.events_blip_until_ms
}

/// Read `EventsStatusSnapshot`.
pub fn events_status_snapshot() -> EventsStatusSnapshot {
    with_extra(|ex| ex.events.clone())
}

/// Hydrate receiver status and webhook endpoints (`events_receiver_status` + `events_list`).
pub fn events_refresh(s: &mut State) {
    let supports_rx = s.rpc.supports_query(&["events_receiver_status"]);
    let supports_list = s.rpc.supports_query(&["events_list"]);
    if !supports_rx && !supports_list {
        return;
    }
    let rev = with_extra_mut(|ex| {
        ex.events_fetch_rev = ex.events_fetch_rev.wrapping_add(1);
        ex.events.loading = true;
        ex.events_fetch_rev
    });
    if supports_rx {
        s.rpc.call::<EventsReceiverStatus>((), move |_s, res, _tx| {
            with_extra_mut(|ex| {
                if ex.events_fetch_rev != rev {
                    return;
                }
                ex.events.loading = false;
                match res {
                    Ok(rx) => {
                        ex.events.receiver = Some(rx);
                        ex.events.error = None;
                    }
                    Err(err) => {
                        if err.code == METHOD_NOT_FOUND_CODE {
                            ex.events.receiver = None;
                            ex.events.error = None;
                        } else {
                            ex.events.error = Some(err.message);
                        }
                    }
                }
            });
        });
    }
    if supports_list {
        s.rpc.call::<EventsList>((), move |_s, res, _tx| {
            with_extra_mut(|ex| {
                if ex.events_fetch_rev != rev {
                    return;
                }
                if let Ok(list) = res {
                    ex.events.endpoints = list;
                }
            });
        });
    }
}

/// Disable the public webhook receiver (`events_receiver_disable`).
pub fn events_disable_receiver(s: &mut State) {
    with_extra_mut(|ex| {
        ex.events.turning_off = true;
        ex.events.disable_error = None;
    });
    if !s.rpc.supports_query(&["events_receiver_disable"]) {
        with_extra_mut(|ex| {
            ex.events.turning_off = false;
            if let Some(rx) = ex.events.receiver.as_mut() {
                rx.state = "stopped".to_string();
            }
        });
        s.ui.close(POPOVER_EVENTS);
        return;
    }
    s.rpc.call::<EventsReceiverDisable>((), |s, res, _tx| match res {
        Ok(rx) => {
            with_extra_mut(|ex| {
                ex.events.turning_off = false;
                ex.events.receiver = Some(rx);
                ex.events.disable_error = None;
            });
            s.ui.close(POPOVER_EVENTS);
        }
        Err(err) => {
            with_extra_mut(|ex| {
                ex.events.turning_off = false;
                ex.events.disable_error = Some(err.message);
            });
        }
    });
}

// ---------------------------------------------------------------------------
// WorkspaceChip transient UI helpers (`components/status/WorkspaceChip.tsx`)
// ---------------------------------------------------------------------------

/// Record an active workspace change and compute the slide direction (`+1` next, `-1` prev).
pub fn ws_note_switch(prev_idx: usize, next_idx: usize, next_id: &str) {
    with_extra_mut(|ex| {
        ex.ws_slide_dir = if next_idx > prev_idx {
            1
        } else if next_idx < prev_idx {
            -1
        } else {
            0
        };
        ex.ws_slide_seq = ex.ws_slide_seq.wrapping_add(1);
        ex.ws_last_active_id = next_id.to_owned();
    });
}

/// Current workspace chip slide direction (`-1`, `0`, `+1`) and sequence counter.
pub fn ws_slide_state(active_id: &str, active_idx: usize, prev_active_idx_fn: impl Fn(&str) -> usize) -> (i8, u64) {
    with_extra_mut(|ex| {
        if ex.ws_last_active_id.is_empty() {
            ex.ws_last_active_id = active_id.to_owned();
        } else if ex.ws_last_active_id != active_id {
            let prev_idx = prev_active_idx_fn(&ex.ws_last_active_id);
            ex.ws_slide_dir = if active_idx > prev_idx { 1 } else { -1 };
            ex.ws_slide_seq = ex.ws_slide_seq.wrapping_add(1);
            ex.ws_last_active_id = active_id.to_owned();
        }
        (ex.ws_slide_dir, ex.ws_slide_seq)
    })
}

/// Right-clicked workspace id inside the `WorkspaceChip` popover.
pub fn ws_action_id() -> Option<String> {
    with_extra(|ex| ex.ws_action_id.clone())
}

pub fn ws_set_action_id(id: Option<String>) {
    with_extra_mut(|ex| {
        ex.ws_action_id = id;
    });
}

/// Currently inline-renaming workspace id inside the `WorkspaceChip` popover.
pub fn ws_renaming_id() -> Option<String> {
    with_extra(|ex| ex.ws_renaming_id.clone())
}

pub fn ws_begin_rename(s: &mut State, id: String, current_name: &str) {
    with_extra_mut(|ex| {
        ex.ws_action_id = None;
        ex.ws_renaming_id = Some(id);
    });
    s.sidebar.spaces.rename_edit.replace_text(current_name);
    let len = s.sidebar.spaces.rename_edit.text.len();
    s.sidebar.spaces.rename_edit.anchor = 0;
    s.sidebar.spaces.rename_edit.focus = len;
}

pub fn ws_cancel_rename(s: &mut State) {
    with_extra_mut(|ex| {
        ex.ws_renaming_id = None;
    });
    s.sidebar.spaces.rename_edit.clear();
}

/// Swipe gesture tracking for `WorkspaceChip` horizontal drag-to-switch (`SWIPE_THRESHOLD_PX = 30.0`).
pub fn ws_swipe_start() {
    with_extra_mut(|ex| {
        ex.ws_swipe_accum_x = 0.0;
        ex.ws_swiped_this_drag = false;
    });
}

pub fn ws_swipe_check(dx: f32, dy: f32) -> i8 {
    with_extra_mut(|ex| {
        ex.ws_swipe_accum_x = dx;
        if ex.ws_swiped_this_drag {
            return 0;
        }
        if dx.abs() >= 30.0 && dx.abs() > dy.abs() * 1.25 {
            ex.ws_swiped_this_drag = true;
            if dx < 0.0 { 1 } else { -1 }
        } else {
            0
        }
    })
}

pub fn ws_swipe_consumed() -> bool {
    with_extra_mut(|ex| {
        let was = ex.ws_swiped_this_drag;
        ex.ws_swiped_this_drag = false;
        was
    })
}
