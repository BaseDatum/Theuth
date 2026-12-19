//! Live Deck runtime store: summary list cache, per-deck `deck_subscribe` live
//! streams, `(run_epoch, seq)` monotonicity & epoch fencing, section-scoped
//! frames/snapshots, optimistic sidebar pins, and bounded `WakeKey::DECK_REFRESH`
//! cadence scheduling.
//!
//! Port of `crates/desktop/ui/src/components/decks/useDeckLive.ts`.
//!
//! Architectural note: `DeckState` and `DeckLiveEntry` in `crate::deck::mod` are
//! frozen read-only seams. All core fields on `s.deck` / `DeckLiveEntry` are kept
//! continuously synchronized, while extended per-deck runtime bookkeeping (section
//! frames/snapshots, runtime status, pending approvals, action results, reconnect
//! backoff, refresh deadlines) lives in a sidecar `Mutex<DeckRuntimeStore>` so
//! `deck-view` and `deck-sections` have full parity without modifying `deck/mod.rs`.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use rune::Tx;
use serde_json::{Value, json};

use crate::app::State;
use crate::bg::wake_keys;
use crate::composer_meta::money::now_ms as wall_now_ms;
use crate::deck::bind::compute_section_bind_report;
use crate::deck::format::{derive_runtime_summary, safe_iso_timestamp};
use crate::deck::types::{
    DeckDetail, DeckLastActionResult, DeckLiveSnapshot, DeckMeshStatus, DeckPin, DeckRetryRequest,
    DeckRuntimeEvent, DeckRuntimeStatus, DeckSnapshot, DeckSourceStatus, DeckStreamOrder,
    DeckSummary, DecksRuntimeState, LiveFrame, PendingApproval, RuntimeSummary,
    ScriptCheckResult, SectionBindReport, SectionRevision,
};
use crate::deck::DeckLiveEntry;
use crate::wire;
use crate::wire::methods::{DeckGet, DeckList, DeckMeshStatus as DeckMeshStatusRpc, DeckSnapshotGet, DeckSnapshots};
use crate::wire::types::{DocKind as WireDocKind, StreamControl};

/// Maximum backoff delay for `deck_subscribe` reconnect attempts (ms).
const RECONNECT_BACKOFF_MS: [u64; 5] = [1_000, 2_000, 5_000, 10_000, 20_000];

/// Minimum allowed auto-refresh cadence for `WakeKey::DECK_REFRESH` (seconds).
const MIN_REFRESH_INTERVAL_SECS: u64 = 5;

/// Sidecar runtime state for one open Deck (supplements frozen `DeckLiveEntry`).
#[derive(Clone, Debug, Default)]
pub struct DeckLiveExtra {
    pub has_synced: bool,
    pub data_version: u64,
    pub runtime: Option<DeckRuntimeStatus>,
    pub live_frame: Option<LiveFrame>,
    pub last_snapshot: Option<DeckSnapshot>,
    pub section_frames: BTreeMap<String, LiveFrame>,
    pub section_snapshots: BTreeMap<String, DeckSnapshot>,
    pub pending_approval: Option<PendingApproval>,
    pub last_result: Option<DeckLastActionResult>,
    pub retry_request: Option<DeckRetryRequest>,
    pub action_busy_count: u32,
    pub in_flight_action_keys: BTreeSet<String>,
    pub control_busy: bool,
    pub subscription_error: Option<String>,
    pub subscription_closed: Option<String>,
    pub reconnect_attempt: u32,
    pub next_reconnect_at_ms: Option<i64>,
    pub pinned_snapshot: Option<DeckSnapshot>,
    pub pinned_snapshot_loading: bool,
    pub snapshots_list: Vec<DeckSnapshot>,
    pub snapshots_loading: bool,
    pub script_check_result: Option<ScriptCheckResult>,
    pub script_check_busy: bool,
    pub section_history: BTreeMap<String, Vec<SectionRevision>>,
    pub last_seen_revs: BTreeMap<String, u64>,
    pub mesh_status: Option<DeckMeshStatus>,
    /// Active auto-refresh interval in seconds for this open Deck (None = manual / no timer).
    pub refresh_interval_secs: Option<u64>,
    /// Next wall-clock epoch ms when `WakeKey::DECK_REFRESH` should trigger a refresh.
    pub next_refresh_at_ms: Option<i64>,
    /// Prevents overlapping detail fetches.
    pub detail_in_flight: bool,
}

#[derive(Default)]
struct DeckRuntimeStore {
    entries: BTreeMap<String, DeckLiveExtra>,
    /// Set to `true` whenever sidecar state changed between frames so `poll()` can request a repaint.
    dirty: bool,
    /// Last known RPC connection generation for reconnect detection.
    last_rpc_generation: u64,
}

static RUNTIME_STORE: OnceLock<Mutex<DeckRuntimeStore>> = OnceLock::new();

fn store_lock() -> &'static Mutex<DeckRuntimeStore> {
    RUNTIME_STORE.get_or_init(|| Mutex::new(DeckRuntimeStore::default()))
}

fn with_store<R>(f: impl FnOnce(&mut DeckRuntimeStore) -> R) -> R {
    let mut guard = match store_lock().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    f(&mut guard)
}

// ---------------------------------------------------------------------------
// Pure ordering, fencing, and data selection helpers (`useDeckLive.ts`)
// ---------------------------------------------------------------------------

/// Compare two `(run_epoch, seq)` stream positions.
pub fn compare_stream_order(a: DeckStreamOrder, b: DeckStreamOrder) -> std::cmp::Ordering {
    a.run_epoch.cmp(&b.run_epoch).then_with(|| a.seq.cmp(&b.seq))
}

/// Returns `true` if `incoming` is at least as new as `current` under `(run_epoch, seq)`
/// monotonicity. Strictly rejects older `run_epoch` or regressive `seq` within the same epoch.
pub fn should_apply_stream_item(
    current: Option<DeckStreamOrder>,
    incoming: DeckStreamOrder,
) -> bool {
    let Some(cur) = current else {
        return true;
    };
    if incoming.run_epoch > cur.run_epoch {
        return true;
    }
    if incoming.run_epoch < cur.run_epoch {
        return false;
    }
    incoming.seq >= cur.seq
}

/// Returns `true` if `incoming` runtime status should replace `current`.
/// Fences stale `run_epoch` updates and avoids regressing `step_count` within the same epoch
/// unless state or error/approval changed.
pub fn should_apply_runtime_status(
    current: Option<&DeckRuntimeStatus>,
    incoming: &DeckRuntimeStatus,
) -> bool {
    let Some(cur) = current else {
        return true;
    };
    if incoming.run_epoch > cur.run_epoch {
        return true;
    }
    if incoming.run_epoch < cur.run_epoch {
        return false;
    }
    if incoming.step_count > cur.step_count {
        return true;
    }
    if incoming.step_count < cur.step_count {
        return false;
    }
    // Same epoch & step_count: accept updates (e.g. pause/resume/approval/stale/mesh).
    true
}

/// Merge a live `DeckRuntimeStatus` into a fetched `DeckDetail` without letting stale
/// `deck_get` responses overwrite a newer streaming `run_epoch` or `step_count`.
pub fn merge_detail_runtime(
    detail: &DeckDetail,
    live_runtime: Option<&DeckRuntimeStatus>,
) -> DeckRuntimeStatus {
    match live_runtime {
        Some(live) if !should_apply_runtime_status(Some(live), &detail.runtime) => live.clone(),
        _ => detail.runtime.clone(),
    }
}

/// Merge an incremental `source_status` event into a Deck's `DeckMeshStatus`.
pub fn merge_source_status(
    mesh: Option<&DeckMeshStatus>,
    deck_id: &str,
    home_engine_id: &str,
    source: DeckSourceStatus,
) -> DeckMeshStatus {
    let mut next = mesh.cloned().unwrap_or_else(|| DeckMeshStatus {
        deck_id: deck_id.to_string(),
        execution_paused_reason: None,
        home_engine_id: home_engine_id.to_string(),
        home_epoch: 0,
        home_online: true,
        is_home: false,
        local_engine_id: String::new(),
        sources: Vec::new(),
    });
    if !home_engine_id.is_empty() && next.home_engine_id.is_empty() {
        next.home_engine_id = home_engine_id.to_string();
    }
    if let Some(existing) = next
        .sources
        .iter_mut()
        .find(|s| s.source_id == source.source_id)
    {
        // Fence stale source epochs.
        if source.last_epoch > existing.last_epoch
            || (source.last_epoch == existing.last_epoch && source.last_seq >= existing.last_seq)
        {
            *existing = source;
        }
    } else {
        next.sources.push(source);
    }
    next
}

/// Pick the newest data payload between a transient `LiveFrame` and a durable `DeckSnapshot`
/// by `(run_epoch, seq)` ordering.
pub fn select_latest_deck_data<'a>(
    live_frame: Option<&'a LiveFrame>,
    last_snapshot: Option<&'a DeckSnapshot>,
) -> Option<&'a Value> {
    match (live_frame, last_snapshot) {
        (Some(frame), Some(snap)) => {
            let fo = DeckStreamOrder::new(frame.run_epoch, frame.seq);
            let so = DeckStreamOrder::new(snap.run_epoch, snap.seq);
            if compare_stream_order(fo, so) != std::cmp::Ordering::Less {
                Some(&frame.data)
            } else {
                Some(&snap.data)
            }
        }
        (Some(frame), None) => Some(&frame.data),
        (None, Some(snap)) => Some(&snap.data),
        (None, None) => None,
    }
}

/// Pick the newest timestamp between a `LiveFrame` and a `DeckSnapshot`.
pub fn select_latest_frame_at<'a>(
    live_frame: Option<&'a LiveFrame>,
    last_snapshot: Option<&'a DeckSnapshot>,
) -> Option<&'a str> {
    match (live_frame, last_snapshot) {
        (Some(frame), Some(snap)) => {
            let fo = DeckStreamOrder::new(frame.run_epoch, frame.seq);
            let so = DeckStreamOrder::new(snap.run_epoch, snap.seq);
            if compare_stream_order(fo, so) != std::cmp::Ordering::Less {
                safe_iso_timestamp(Some(frame.emitted_at.as_str()))
            } else {
                safe_iso_timestamp(Some(snap.created_at.as_str()))
            }
        }
        (Some(frame), None) => safe_iso_timestamp(Some(frame.emitted_at.as_str())),
        (None, Some(snap)) => safe_iso_timestamp(Some(snap.created_at.as_str())),
        (None, None) => None,
    }
}

/// Resolve the effective live data for a specific section:
/// 1. If a historical snapshot is pinned (`pinned_snapshot`), always render that snapshot.
/// 2. Otherwise prefer section-scoped frame/snapshot when present, falling back to global.
pub fn select_section_deck_data<'a>(
    section_id: &str,
    section_frames: &'a BTreeMap<String, LiveFrame>,
    section_snapshots: &'a BTreeMap<String, DeckSnapshot>,
    global_frame: Option<&'a LiveFrame>,
    global_snapshot: Option<&'a DeckSnapshot>,
    pinned_snapshot: Option<&'a DeckSnapshot>,
) -> Option<&'a Value> {
    if let Some(pinned) = pinned_snapshot {
        return Some(&pinned.data);
    }
    let sf = section_frames.get(section_id);
    let ss = section_snapshots.get(section_id);
    if sf.is_some() || ss.is_some() {
        return select_latest_deck_data(sf, ss);
    }
    select_latest_deck_data(global_frame, global_snapshot)
}

/// Apply an optimistic sidebar pin mutation to a `Vec<DeckSummary>` list (`useDeckLive.ts`).
pub fn apply_optimistic_deck_pin(
    list: &mut [DeckSummary],
    deck_id: &str,
    pin: Option<DeckPin>,
) -> Option<Option<DeckPin>> {
    let item = list.iter_mut().find(|d| d.id == deck_id)?;
    let prev = item.pin.clone();
    item.pin = pin;
    Some(prev)
}

// ---------------------------------------------------------------------------
// Read-only getters for `deck-view` and `deck-sections`
// ---------------------------------------------------------------------------

/// Return a complete read-only snapshot of an open Deck's extended runtime state.
pub fn live_snapshot(deck_id: &str) -> DeckLiveSnapshot {
    with_store(|st| {
        let Some(ex) = st.entries.get(deck_id) else {
            return DeckLiveSnapshot {
                deck_id: deck_id.to_string(),
                ..Default::default()
            };
        };
        let last_frame_at = select_latest_frame_at(ex.live_frame.as_ref(), ex.last_snapshot.as_ref())
            .map(str::to_string);
        DeckLiveSnapshot {
            deck_id: deck_id.to_string(),
            has_synced: ex.has_synced,
            data_version: ex.data_version,
            runtime: ex.runtime.clone(),
            live_frame: ex.live_frame.clone(),
            last_snapshot: ex.last_snapshot.clone(),
            section_frames: ex.section_frames.clone(),
            section_snapshots: ex.section_snapshots.clone(),
            pending_approval: ex.pending_approval.clone(),
            last_result: ex.last_result.clone(),
            retry_request: ex.retry_request.clone(),
            action_busy: ex.action_busy_count > 0,
            control_busy: ex.control_busy,
            subscription_error: ex.subscription_error.clone(),
            subscription_closed: ex.subscription_closed.clone(),
            pinned_snapshot: ex.pinned_snapshot.clone(),
            pinned_snapshot_loading: ex.pinned_snapshot_loading,
            snapshots_list: ex.snapshots_list.clone(),
            snapshots_loading: ex.snapshots_loading,
            script_check_result: ex.script_check_result.clone(),
            script_check_busy: ex.script_check_busy,
            section_history: ex.section_history.clone(),
            refresh_interval_secs: ex.refresh_interval_secs,
            next_refresh_at_ms: ex.next_refresh_at_ms,
            mesh_status: ex
                .mesh_status
                .clone()
                .or_else(|| ex.runtime.as_ref().and_then(|r| r.mesh.clone())),
            last_frame_at,
        }
    })
}

/// Resolve the effective JSON data payload for a Deck (or one section) taking into
/// account pinned historical snapshots, section-scoped live frames, and `DeckLiveEntry.live_data`.
pub fn effective_live_data(s: &State, deck_id: &str, section_id: Option<&str>) -> Option<Value> {
    let from_sidecar = with_store(|st| {
        let ex = st.entries.get(deck_id)?;
        if let Some(sec_id) = section_id {
            select_section_deck_data(
                sec_id,
                &ex.section_frames,
                &ex.section_snapshots,
                ex.live_frame.as_ref(),
                ex.last_snapshot.as_ref(),
                ex.pinned_snapshot.as_ref(),
            )
            .cloned()
        } else if let Some(pinned) = ex.pinned_snapshot.as_ref() {
            Some(pinned.data.clone())
        } else {
            select_latest_deck_data(ex.live_frame.as_ref(), ex.last_snapshot.as_ref()).cloned()
        }
    });
    from_sidecar.or_else(|| s.deck.open.get(deck_id).and_then(|e| e.live_data.clone()))
}

/// Compute up-to-date `RuntimeSummary` for an open Deck.
pub fn runtime_summary_for_deck(s: &State, deck_id: &str) -> RuntimeSummary {
    let detail = s.deck.open.get(deck_id).and_then(|e| e.detail.as_ref());
    let snap = live_snapshot(deck_id);
    derive_runtime_summary(detail, snap.runtime.as_ref(), snap.last_frame_at.as_deref())
}

/// Compute live per-section `SectionBindReport` list for an open Deck.
pub fn bind_reports_for_deck(s: &State, deck_id: &str) -> Vec<SectionBindReport> {
    let Some(entry) = s.deck.open.get(deck_id) else {
        return Vec::new();
    };
    let Some(detail) = entry.detail.as_ref() else {
        return Vec::new();
    };
    let snap = live_snapshot(deck_id);
    let last_frame_at = snap
        .last_frame_at
        .as_deref()
        .or(detail.runtime_summary.last_frame_at.as_deref());

    detail
        .doc
        .sections
        .iter()
        .map(|sec| {
            let data = select_section_deck_data(
                &sec.id,
                &snap.section_frames,
                &snap.section_snapshots,
                snap.live_frame.as_ref(),
                snap.last_snapshot.as_ref(),
                snap.pinned_snapshot.as_ref(),
            )
            .or(entry.live_data.as_ref());
            compute_section_bind_report(sec, data, last_frame_at)
        })
        .collect()
}

/// Read the last known revision counter for a section (used for CAS `expected_rev`).
pub fn last_seen_section_rev(s: &State, deck_id: &str, section_id: &str) -> Option<u64> {
    with_store(|st| {
        st.entries
            .get(deck_id)
            .and_then(|e| e.last_seen_revs.get(section_id).copied())
    })
    .or_else(|| {
        s.deck
            .open
            .get(deck_id)
            .and_then(|e| e.detail.as_ref())
            .and_then(|d| {
                d.doc
                    .sections
                    .iter()
                    .chain(d.doc.archived_sections.iter())
                    .find(|sec| sec.id == section_id)
                    .map(|sec| sec.rev)
            })
    })
}

// ---------------------------------------------------------------------------
// Internal mutators invoked by `rpc.rs`
// ---------------------------------------------------------------------------

pub(crate) fn mark_dirty() {
    with_store(|st| st.dirty = true);
}

pub(crate) fn set_control_busy(deck_id: &str, busy: bool) {
    with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        ex.control_busy = busy;
        st.dirty = true;
    });
}

pub(crate) fn begin_action(deck_id: &str, dedupe_key: &str) -> bool {
    with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        if !ex.in_flight_action_keys.insert(dedupe_key.to_string()) {
            return false;
        }
        ex.action_busy_count = ex.action_busy_count.saturating_add(1);
        ex.retry_request = None;
        st.dirty = true;
        true
    })
}

pub(crate) fn finish_action(
    deck_id: &str,
    dedupe_key: &str,
    result: Option<DeckLastActionResult>,
    retry: Option<DeckRetryRequest>,
) {
    with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        ex.in_flight_action_keys.remove(dedupe_key);
        ex.action_busy_count = ex.action_busy_count.saturating_sub(1);
        if let Some(res) = result {
            ex.last_result = Some(res);
        }
        ex.retry_request = retry;
        st.dirty = true;
    });
}

pub(crate) fn clear_retry_request(deck_id: &str) {
    with_store(|st| {
        if let Some(ex) = st.entries.get_mut(deck_id) {
            ex.retry_request = None;
            st.dirty = true;
        }
    });
}

pub(crate) fn set_script_check_busy(deck_id: &str, busy: bool) {
    with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        ex.script_check_busy = busy;
        st.dirty = true;
    });
}

pub(crate) fn store_script_check_result(
    s: &mut State,
    deck_id: &str,
    res: ScriptCheckResult,
) {
    let summary = format_script_check_output(&res);
    if let Some(entry) = s.deck.open.get_mut(deck_id) {
        entry.script_check_output = Some(summary);
    }
    with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        ex.script_check_busy = false;
        ex.script_check_result = Some(res);
        st.dirty = true;
    });
}

fn format_script_check_output(res: &ScriptCheckResult) -> String {
    if res.ok {
        return "Check passed — no type or runtime errors.".to_string();
    }
    let mut lines = Vec::new();
    if let Some(exc) = res.exception.as_deref().filter(|e| !e.trim().is_empty()) {
        lines.push(format!("Exception: {exc}"));
    }
    for err in &res.type_errors {
        let loc = match (err.line, err.column) {
            (Some(l), Some(c)) => format!("line {l}:{c}: "),
            (Some(l), None) => format!("line {l}: "),
            _ => String::new(),
        };
        lines.push(format!("{loc}{}", err.message));
    }
    if lines.is_empty() {
        "Check failed.".to_string()
    } else {
        lines.join("\n")
    }
}

pub(crate) fn store_section_history(
    deck_id: &str,
    section_id: &str,
    revisions: Vec<SectionRevision>,
) {
    with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        ex.section_history.insert(section_id.to_string(), revisions);
        st.dirty = true;
    });
}

pub(crate) fn store_mesh_status(deck_id: &str, mesh: DeckMeshStatus) {
    with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        ex.mesh_status = Some(mesh);
        st.dirty = true;
    });
}

pub(crate) fn apply_runtime_status(s: &mut State, deck_id: &str, incoming: DeckRuntimeStatus) {
    let applied = with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        if !should_apply_runtime_status(ex.runtime.as_ref(), &incoming) {
            return false;
        }
        // Clear pending approval when runtime leaves WaitingApproval or approval cleared.
        if let Some(pa) = incoming.pending_approval.clone() {
            ex.pending_approval = Some(pa);
        } else if incoming.state != DecksRuntimeState::WaitingApproval {
            ex.pending_approval = None;
        }
        if let Some(mesh) = incoming.mesh.clone() {
            ex.mesh_status = Some(mesh);
        }
        ex.runtime = Some(incoming.clone());
        st.dirty = true;
        true
    });

    if !applied {
        return;
    }

    if let Some(entry) = s.deck.open.get_mut(deck_id) {
        if incoming.run_epoch > entry.run_epoch {
            entry.run_epoch = incoming.run_epoch;
            entry.last_seq = 0;
        }
        if let Some(detail) = entry.detail.as_mut() {
            detail.runtime = incoming.clone();
            detail.runtime_summary = derive_runtime_summary(
                Some(detail),
                Some(&incoming),
                detail.runtime_summary.last_frame_at.as_deref(),
            );
        }
    }

    // Mirror state/stale/trusted onto the cached DeckSummary list row.
    if let Some(sum) = s.deck.list.iter_mut().find(|d| d.id == deck_id) {
        sum.state = incoming.state;
        sum.stale = incoming.stale;
        sum.active_rev = incoming.active_rev;
        sum.pending_rev = incoming.pending_rev;
        sum.trusted = incoming.trusted;
    }
}

pub(crate) fn apply_runtime_summary_update(
    s: &mut State,
    deck_id: &str,
    summary: RuntimeSummary,
    tx: &mut Tx,
) {
    let interval = summary
        .interval_secs
        .filter(|&secs| secs >= MIN_REFRESH_INTERVAL_SECS);
    if let Some(entry) = s.deck.open.get_mut(deck_id)
        && let Some(detail) = entry.detail.as_mut()
    {
        detail.runtime_summary = summary;
    }
    set_refresh_interval(s, deck_id, interval, tx);
}

pub(crate) fn apply_detail(s: &mut State, deck_id: &str, mut detail: DeckDetail, tx: &mut Tx) {
    let now = wall_now_ms() as i64;
    let interval_secs = detail
        .runtime_summary
        .interval_secs
        .or_else(|| detail.active_script.as_ref().and_then(|sc| sc.interval_secs))
        .filter(|&secs| secs >= MIN_REFRESH_INTERVAL_SECS);

    let (merged_runtime, latest_data, run_epoch, last_seq) = with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        ex.detail_in_flight = false;

        let merged_rt = merge_detail_runtime(&detail, ex.runtime.as_ref());
        ex.runtime = Some(merged_rt.clone());
        if let Some(mesh) = merged_rt.mesh.clone() {
            ex.mesh_status = Some(mesh);
        }
        if let Some(pa) = merged_rt.pending_approval.clone() {
            ex.pending_approval = Some(pa);
        } else if merged_rt.state != DecksRuntimeState::WaitingApproval {
            ex.pending_approval = None;
        }

        // Update monotonic section revision tracking for CAS.
        ex.last_seen_revs.clear();
        for sec in detail
            .doc
            .sections
            .iter()
            .chain(detail.doc.archived_sections.iter())
        {
            ex.last_seen_revs.insert(sec.id.clone(), sec.rev);
        }

        // Apply `live_frame` and `last_snapshot` from detail only if newer under `(run_epoch, seq)`.
        if let Some(frame) = detail.live_frame.clone() {
            apply_frame_to_extra(ex, frame);
        }
        if let Some(snap) = detail.last_snapshot.clone() {
            apply_snapshot_to_extra(ex, snap);
        }

        // Update auto-refresh interval only for open decks with an active refresh cadence.
        let prev_interval = ex.refresh_interval_secs;
        ex.refresh_interval_secs = interval_secs;
        match interval_secs {
            Some(secs) => {
                if prev_interval != Some(secs) || ex.next_refresh_at_ms.is_none() {
                    ex.next_refresh_at_ms = Some(now + (secs as i64) * 1_000);
                }
            }
            None => {
                ex.next_refresh_at_ms = None;
            }
        }

        let latest_val = if let Some(pinned) = ex.pinned_snapshot.as_ref() {
            Some(pinned.data.clone())
        } else {
            select_latest_deck_data(ex.live_frame.as_ref(), ex.last_snapshot.as_ref()).cloned()
        };
        let (ep, seq) = highest_order(ex.live_frame.as_ref(), ex.last_snapshot.as_ref(), &merged_rt);
        st.dirty = true;
        (merged_rt, latest_val, ep, seq)
    });

    detail.runtime = merged_runtime;
    if let Some(entry) = s.deck.open.get_mut(deck_id) {
        entry.loading = false;
        entry.error = None;
        entry.run_epoch = run_epoch;
        entry.last_seq = last_seq;
        if let Some(val) = latest_data {
            entry.live_data = Some(val);
        }
        // Seed script draft if user hasn't started editing one yet.
        if entry.script_draft.is_empty()
            && let Some(script) = detail
                .pending_script
                .as_ref()
                .or(detail.active_script.as_ref())
        {
            entry.script_draft = script.code.clone();
        }
        entry.detail = Some(detail.clone());
    }

    // Keep cached summary list consistent with newly loaded detail.
    if let Some(sum) = s.deck.list.iter_mut().find(|d| d.id == deck_id) {
        sum.title = detail.doc.title.clone();
        sum.description = detail.doc.description.clone();
        sum.section_count = detail.doc.sections.len() as u64;
        sum.state = detail.runtime.state;
        sum.stale = detail.runtime.stale;
        sum.active_rev = detail.runtime.active_rev;
        sum.pending_rev = detail.runtime.pending_rev;
        sum.trusted = detail.runtime.trusted;
    }

    rearm_deck_refresh_wake(s, tx);
}

fn highest_order(
    frame: Option<&LiveFrame>,
    snap: Option<&DeckSnapshot>,
    rt: &DeckRuntimeStatus,
) -> (u64, u64) {
    let mut best = DeckStreamOrder::new(rt.run_epoch, 0);
    if let Some(f) = frame {
        let fo = DeckStreamOrder::new(f.run_epoch, f.seq);
        if compare_stream_order(fo, best) == std::cmp::Ordering::Greater {
            best = fo;
        }
    }
    if let Some(sn) = snap {
        let so = DeckStreamOrder::new(sn.run_epoch, sn.seq);
        if compare_stream_order(so, best) == std::cmp::Ordering::Greater {
            best = so;
        }
    }
    (best.run_epoch, best.seq)
}

fn apply_frame_to_extra(ex: &mut DeckLiveExtra, frame: LiveFrame) -> bool {
    let incoming = DeckStreamOrder::new(frame.run_epoch, frame.seq);
    if let Some(section_id) = frame.section.as_deref().filter(|s| !s.is_empty()) {
        let cur = ex
            .section_frames
            .get(section_id)
            .map(|f| DeckStreamOrder::new(f.run_epoch, f.seq));
        if !should_apply_stream_item(cur, incoming) {
            return false;
        }
        ex.section_frames.insert(section_id.to_string(), frame);
    } else {
        let cur = ex
            .live_frame
            .as_ref()
            .map(|f| DeckStreamOrder::new(f.run_epoch, f.seq));
        if !should_apply_stream_item(cur, incoming) {
            return false;
        }
        // If run_epoch advanced, clear stale section-scoped frames from older epochs.
        if let Some(prev) = ex.live_frame.as_ref()
            && frame.run_epoch > prev.run_epoch
        {
            ex.section_frames.retain(|_, f| f.run_epoch >= frame.run_epoch);
        }
        ex.live_frame = Some(frame);
    }
    ex.data_version = ex.data_version.wrapping_add(1);
    true
}

fn apply_snapshot_to_extra(ex: &mut DeckLiveExtra, snap: DeckSnapshot) -> bool {
    let incoming = DeckStreamOrder::new(snap.run_epoch, snap.seq);
    if let Some(section_id) = snap.section.as_deref().filter(|s| !s.is_empty()) {
        let cur = ex
            .section_snapshots
            .get(section_id)
            .map(|sn| DeckStreamOrder::new(sn.run_epoch, sn.seq));
        if !should_apply_stream_item(cur, incoming) {
            return false;
        }
        ex.section_snapshots.insert(section_id.to_string(), snap);
    } else {
        let cur = ex
            .last_snapshot
            .as_ref()
            .map(|sn| DeckStreamOrder::new(sn.run_epoch, sn.seq));
        if !should_apply_stream_item(cur, incoming) {
            return false;
        }
        ex.last_snapshot = Some(snap);
    }
    ex.data_version = ex.data_version.wrapping_add(1);
    true
}

// ---------------------------------------------------------------------------
// Frozen public seams & lifecycle API
// ---------------------------------------------------------------------------

/// Frozen seam: load the global Deck summary list once (unless already loaded/loading).
pub fn ensure_list_loaded(s: &mut State) {
    if s.deck.list_loaded || s.deck.list_loading {
        return;
    }
    refresh_list(s);
}

/// Force-reload the Deck summary list from the engine (`deck_list`).
pub fn refresh_list(s: &mut State) {
    if s.deck.list_loading {
        return;
    }
    s.deck.list_loading = true;
    s.rpc.call::<DeckList>((Some(200),), |s, res, _tx| {
        s.deck.list_loading = false;
        match res {
            Ok(mut list) => {
                list.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
                s.deck.list = list;
                s.deck.list_loaded = true;
            }
            Err(_) => {
                // Keep previous list if any; allow retry on next ensure_list_loaded.
            }
        }
    });
}

/// Frozen seam: ensure an open Deck entry exists, fetch `deck_get`, and subscribe to
/// its per-Deck live stream (`deck_subscribe`).
pub fn ensure_loaded(s: &mut State, deck_id: &str, tx: &mut Tx) {
    let trimmed = deck_id.trim();
    if trimmed.is_empty() {
        return;
    }

    let needs_detail;
    let needs_stream;

    if let Some(entry) = s.deck.open.get(trimmed) {
        needs_detail = entry.detail.is_none() && !entry.loading;
        needs_stream = entry.stream_handle.is_none();
    } else {
        s.deck.open.insert(
            trimmed.to_string(),
            DeckLiveEntry {
                deck_id: trimmed.to_string(),
                loading: false,
                ..Default::default()
            },
        );
        with_store(|st| {
            st.entries.entry(trimmed.to_string()).or_default();
        });
        needs_detail = true;
        needs_stream = true;
    }

    if needs_detail {
        refresh_detail(s, trimmed);
    }
    if needs_stream {
        subscribe_deck(s, trimmed, tx);
    }
    rearm_deck_refresh_wake(s, tx);
}

/// Fetch fresh `deck_get` detail for an open Deck.
pub fn refresh_detail(s: &mut State, deck_id: &str) {
    let already_in_flight = with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        if ex.detail_in_flight {
            true
        } else {
            ex.detail_in_flight = true;
            false
        }
    });
    if already_in_flight {
        return;
    }

    if let Some(entry) = s.deck.open.get_mut(deck_id) {
        if entry.detail.is_none() {
            entry.loading = true;
        }
        entry.error = None;
    }

    let id = deck_id.to_string();
    s.rpc.call::<DeckGet>((id.clone(),), move |s, res, tx| match res {
        Ok(detail) => {
            apply_detail(s, &id, detail, tx);
        }
        Err(err) => {
            with_store(|st| {
                if let Some(ex) = st.entries.get_mut(&id) {
                    ex.detail_in_flight = false;
                }
                st.dirty = true;
            });
            if let Some(entry) = s.deck.open.get_mut(&id) {
                entry.loading = false;
                entry.error = Some(err.message);
            }
        }
    });
}

/// Refresh mesh ownership & per-source health (`deck_mesh_status`) for an open Deck.
pub fn refresh_mesh_status(s: &mut State, deck_id: &str) {
    let id = deck_id.to_string();
    s.rpc
        .call::<DeckMeshStatusRpc>((id.clone(),), move |_s, res, _tx| {
            if let Ok(mesh) = res {
                store_mesh_status(&id, mesh);
            }
        });
}

/// Load recent durable snapshots for a Deck (`deck_snapshots`).
pub fn load_snapshots(s: &mut State, deck_id: &str, limit: Option<u32>) {
    with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        ex.snapshots_loading = true;
        st.dirty = true;
    });
    let id = deck_id.to_string();
    s.rpc
        .call::<DeckSnapshots>((id.clone(), limit), move |_s, res, _tx| {
            with_store(|st| {
                let ex = st.entries.entry(id.clone()).or_default();
                ex.snapshots_loading = false;
                if let Ok(list) = res {
                    ex.snapshots_list = list;
                }
                st.dirty = true;
            });
        });
}

/// Pin (or clear) a historical snapshot on an open Deck (`selected_snapshot_id`).
pub fn set_pinned_snapshot(s: &mut State, deck_id: &str, snapshot_id: Option<String>) {
    let Some(snap_id) = snapshot_id.filter(|v| !v.trim().is_empty()) else {
        let live_val = with_store(|st| {
            let ex = st.entries.entry(deck_id.to_string()).or_default();
            ex.pinned_snapshot = None;
            ex.pinned_snapshot_loading = false;
            st.dirty = true;
            select_latest_deck_data(ex.live_frame.as_ref(), ex.last_snapshot.as_ref()).cloned()
        });
        if let Some(entry) = s.deck.open.get_mut(deck_id) {
            entry.selected_snapshot_id = None;
            if let Some(val) = live_val {
                entry.live_data = Some(val);
            }
        }
        return;
    };

    if let Some(entry) = s.deck.open.get_mut(deck_id) {
        entry.selected_snapshot_id = Some(snap_id.clone());
    }

    // Check already-loaded snapshots list first for zero-latency pin switching.
    let cached = with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        if let Some(found) = ex
            .snapshots_list
            .iter()
            .find(|sn| sn.snapshot_id == snap_id)
            .cloned()
        {
            ex.pinned_snapshot = Some(found.clone());
            ex.pinned_snapshot_loading = false;
            st.dirty = true;
            Some(found)
        } else {
            ex.pinned_snapshot_loading = true;
            st.dirty = true;
            None
        }
    });

    if let Some(found) = cached {
        if let Some(entry) = s.deck.open.get_mut(deck_id) {
            entry.live_data = Some(found.data);
        }
        return;
    }

    let id = deck_id.to_string();
    let target_snap_id = snap_id.clone();
    s.rpc
        .call::<DeckSnapshotGet>((id.clone(), snap_id), move |s, res, _tx| {
            let still_selected = s
                .deck
                .open
                .get(&id)
                .and_then(|e| e.selected_snapshot_id.as_deref())
                == Some(target_snap_id.as_str());
            if !still_selected {
                return;
            }
            match res {
                Ok(Some(snap)) => {
                    if let Some(entry) = s.deck.open.get_mut(&id) {
                        entry.live_data = Some(snap.data.clone());
                    }
                    with_store(|st| {
                        let ex = st.entries.entry(id.clone()).or_default();
                        ex.pinned_snapshot = Some(snap);
                        ex.pinned_snapshot_loading = false;
                        st.dirty = true;
                    });
                }
                Ok(None) | Err(_) => {
                    with_store(|st| {
                        if let Some(ex) = st.entries.get_mut(&id) {
                            ex.pinned_snapshot_loading = false;
                        }
                        st.dirty = true;
                    });
                }
            }
        });
}

/// Configure (or disable) the auto-refresh interval for an open Deck and rearm or
/// cancel `WakeKey::DECK_REFRESH` immediately.
pub fn set_refresh_interval(
    s: &State,
    deck_id: &str,
    interval_secs: Option<u64>,
    tx: &mut Tx,
) {
    let clamped = interval_secs.filter(|&secs| secs >= MIN_REFRESH_INTERVAL_SECS);
    let now = wall_now_ms() as i64;
    with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        ex.refresh_interval_secs = clamped;
        ex.next_refresh_at_ms = clamped.map(|secs| now + (secs as i64) * 1_000);
        st.dirty = true;
    });
    rearm_deck_refresh_wake(s, tx);
}

/// Subscribe to a Deck's per-Deck live runtime stream (`deck_subscribe` / `deck_unsubscribe`).
pub fn subscribe_deck(s: &mut State, deck_id: &str, tx: &mut Tx) {
    // Unsubscribe any previous handle cleanly.
    if let Some(prev_handle) = s
        .deck
        .open
        .get_mut(deck_id)
        .and_then(|e| e.stream_handle.take())
    {
        s.rpc.unsubscribe_stream(prev_handle);
    }

    with_store(|st| {
        let ex = st.entries.entry(deck_id.to_string()).or_default();
        ex.subscription_error = None;
        ex.subscription_closed = None;
        ex.next_reconnect_at_ms = None;
        st.dirty = true;
    });

    let id = deck_id.to_string();
    let handle_id = s.rpc.subscribe_stream(
        "deck_subscribe",
        json!([id]),
        "deck_unsubscribe",
        move |s, item, tx| {
            handle_stream_item(s, &id, item, tx);
        },
    );

    if let Some(entry) = s.deck.open.get_mut(deck_id) {
        entry.stream_handle = Some(handle_id);
    }
    rearm_deck_refresh_wake(s, tx);
}

/// Unsubscribe from a Deck's live stream without removing the entry from `s.deck.open`.
pub fn unsubscribe_deck(s: &mut State, deck_id: &str, tx: &mut Tx) {
    if let Some(handle_id) = s
        .deck
        .open
        .get_mut(deck_id)
        .and_then(|e| e.stream_handle.take())
    {
        s.rpc.unsubscribe_stream(handle_id);
    }
    with_store(|st| {
        if let Some(ex) = st.entries.get_mut(deck_id) {
            ex.next_reconnect_at_ms = None;
            ex.next_refresh_at_ms = None;
        }
    });
    rearm_deck_refresh_wake(s, tx);
}

/// Close an open Deck: unsubscribe its stream, remove its state, and cancel
/// `WakeKey::DECK_REFRESH` immediately if no remaining open deck needs a refresh timer.
pub fn close_deck(s: &mut State, deck_id: &str, tx: &mut Tx) {
    close_deck_without_tx(s, deck_id);
    rearm_deck_refresh_wake(s, tx);
}

/// Close an open Deck when `&mut Tx` is unavailable (e.g. from `panes::close_leaves`).
/// `store::poll` cancels or re-arms `WakeKey::DECK_REFRESH` on the next tick.
pub fn close_deck_without_tx(s: &mut State, deck_id: &str) {
    if let Some(entry) = s.deck.open.remove(deck_id)
        && let Some(handle_id) = entry.stream_handle
    {
        s.rpc.unsubscribe_stream(handle_id);
    }
    with_store(|st| {
        st.entries.remove(deck_id);
        st.dirty = true;
    });
}

fn handle_stream_item(s: &mut State, deck_id: &str, item: Value, tx: &mut Tx) {
    // Ignore notifications arriving after the deck was closed.
    if !s.deck.open.contains_key(deck_id) {
        return;
    }

    let event: DeckRuntimeEvent = match serde_json::from_value(item) {
        Ok(ev) => ev,
        Err(_) => return,
    };

    match event {
        DeckRuntimeEvent::Sync {
            last_snapshot,
            live_frame,
            status,
        } => {
            let (latest_val, ep, seq) = with_store(|st| {
                let ex = st.entries.entry(deck_id.to_string()).or_default();
                ex.has_synced = true;
                ex.subscription_error = None;
                ex.subscription_closed = None;
                ex.reconnect_attempt = 0;
                ex.next_reconnect_at_ms = None;

                if let Some(f) = live_frame {
                    apply_frame_to_extra(ex, f);
                }
                if let Some(sn) = last_snapshot {
                    apply_snapshot_to_extra(ex, sn);
                }
                let latest = if let Some(pinned) = ex.pinned_snapshot.as_ref() {
                    Some(pinned.data.clone())
                } else {
                    select_latest_deck_data(ex.live_frame.as_ref(), ex.last_snapshot.as_ref())
                        .cloned()
                };
                let (ep, seq) = highest_order(ex.live_frame.as_ref(), ex.last_snapshot.as_ref(), &status);
                st.dirty = true;
                (latest, ep, seq)
            });

            apply_runtime_status(s, deck_id, status);
            if let Some(entry) = s.deck.open.get_mut(deck_id) {
                entry.run_epoch = ep;
                entry.last_seq = seq;
                if let Some(val) = latest_val {
                    entry.live_data = Some(val);
                }
            }
            rearm_deck_refresh_wake(s, tx);
        }
        DeckRuntimeEvent::LiveFrame { frame } => {
            let update = with_store(|st| {
                let ex = st.entries.entry(deck_id.to_string()).or_default();
                if !apply_frame_to_extra(ex, frame) {
                    return None;
                }
                let latest = if ex.pinned_snapshot.is_some() {
                    None
                } else {
                    select_latest_deck_data(ex.live_frame.as_ref(), ex.last_snapshot.as_ref())
                        .cloned()
                };
                let (ep, seq) = ex
                    .live_frame
                    .as_ref()
                    .map(|f| (f.run_epoch, f.seq))
                    .unwrap_or((0, 0));
                st.dirty = true;
                Some((latest, ep, seq))
            });

            if let Some((latest_val, ep, seq)) = update
                && let Some(entry) = s.deck.open.get_mut(deck_id)
            {
                if ep > entry.run_epoch || (ep == entry.run_epoch && seq >= entry.last_seq) {
                    entry.run_epoch = ep;
                    entry.last_seq = seq;
                }
                if let Some(val) = latest_val {
                    entry.live_data = Some(val);
                }
            }
        }
        DeckRuntimeEvent::Snapshot { snapshot } => {
            let update = with_store(|st| {
                let ex = st.entries.entry(deck_id.to_string()).or_default();
                if !apply_snapshot_to_extra(ex, snapshot.clone()) {
                    return None;
                }
                // Prepend to cached snapshots list if loaded.
                if !ex.snapshots_list.is_empty()
                    && !ex
                        .snapshots_list
                        .iter()
                        .any(|sn| sn.snapshot_id == snapshot.snapshot_id)
                {
                    ex.snapshots_list.insert(0, snapshot.clone());
                    if ex.snapshots_list.len() > 50 {
                        ex.snapshots_list.truncate(50);
                    }
                }
                let latest = if ex.pinned_snapshot.is_some() {
                    None
                } else {
                    select_latest_deck_data(ex.live_frame.as_ref(), ex.last_snapshot.as_ref())
                        .cloned()
                };
                let (ep, seq) = (snapshot.run_epoch, snapshot.seq);
                st.dirty = true;
                Some((latest, ep, seq))
            });

            if let Some((latest_val, ep, seq)) = update
                && let Some(entry) = s.deck.open.get_mut(deck_id)
            {
                if ep > entry.run_epoch || (ep == entry.run_epoch && seq >= entry.last_seq) {
                    entry.run_epoch = ep;
                    entry.last_seq = seq;
                }
                if let Some(val) = latest_val {
                    entry.live_data = Some(val);
                }
            }
        }
        DeckRuntimeEvent::Status { status } => {
            apply_runtime_status(s, deck_id, status);
        }
        DeckRuntimeEvent::SourceStatus {
            deck_id: ev_deck_id,
            home_engine_id,
            source,
        } => {
            with_store(|st| {
                let ex = st.entries.entry(deck_id.to_string()).or_default();
                let next_mesh = merge_source_status(
                    ex.mesh_status
                        .as_ref()
                        .or_else(|| ex.runtime.as_ref().and_then(|r| r.mesh.as_ref())),
                    &ev_deck_id,
                    &home_engine_id,
                    source,
                );
                if let Some(rt) = ex.runtime.as_mut() {
                    rt.mesh = Some(next_mesh.clone());
                }
                ex.mesh_status = Some(next_mesh);
                st.dirty = true;
            });
        }
        DeckRuntimeEvent::ApprovalPending { approval } => {
            with_store(|st| {
                let ex = st.entries.entry(deck_id.to_string()).or_default();
                ex.pending_approval = Some(approval.clone());
                if let Some(rt) = ex.runtime.as_mut() {
                    rt.pending_approval = Some(approval);
                    rt.state = DecksRuntimeState::WaitingApproval;
                }
                st.dirty = true;
            });
        }
        DeckRuntimeEvent::ApprovalCleared { approval_id, .. } => {
            with_store(|st| {
                let ex = st.entries.entry(deck_id.to_string()).or_default();
                if ex
                    .pending_approval
                    .as_ref()
                    .is_some_and(|pa| pa.approval_id == approval_id)
                {
                    ex.pending_approval = None;
                }
                if let Some(rt) = ex.runtime.as_mut()
                    && rt
                        .pending_approval
                        .as_ref()
                        .is_some_and(|pa| pa.approval_id == approval_id)
                {
                    rt.pending_approval = None;
                }
                st.dirty = true;
            });
        }
        DeckRuntimeEvent::Closed { reason } => {
            // Release dead stream handle; schedule reconnect unless the deck was deleted.
            if let Some(handle_id) = s
                .deck
                .open
                .get_mut(deck_id)
                .and_then(|e| e.stream_handle.take())
            {
                s.rpc.unsubscribe_stream(handle_id);
            }
            let is_deleted = reason.to_ascii_lowercase().contains("deleted");
            let now = wall_now_ms() as i64;
            with_store(|st| {
                let ex = st.entries.entry(deck_id.to_string()).or_default();
                ex.subscription_closed = Some(reason.clone());
                if !is_deleted {
                    let idx = (ex.reconnect_attempt as usize).min(RECONNECT_BACKOFF_MS.len() - 1);
                    let delay = RECONNECT_BACKOFF_MS[idx] as i64;
                    ex.reconnect_attempt = ex.reconnect_attempt.saturating_add(1);
                    ex.next_reconnect_at_ms = Some(now + delay);
                } else {
                    ex.next_reconnect_at_ms = None;
                }
                st.dirty = true;
            });
            rearm_deck_refresh_wake(s, tx);
        }
    }
}

/// Frozen seam: handle global wire events affecting Decks.
pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    match ev {
        wire::Event::DecksChanged(chg) => {
            if chg.deleted {
                s.deck.list.retain(|d| d.id != chg.deck_id);
                if s.deck.open.contains_key(&chg.deck_id) {
                    close_deck(s, &chg.deck_id, tx);
                }
            } else {
                // Optimistically update title/timestamp on cached summary, then refresh list if needed.
                if let Some(existing) = s.deck.list.iter_mut().find(|d| d.id == chg.deck_id) {
                    if !chg.title.is_empty() {
                        existing.title = chg.title.clone();
                    }
                    existing.updated_ms = chg.updated_ms;
                }
                if s.deck.list_loaded {
                    refresh_list(s);
                }
                if s.deck.open.contains_key(&chg.deck_id) {
                    refresh_detail(s, &chg.deck_id);
                }
            }
        }
        wire::Event::DocumentChanged(doc) if doc.kind == WireDocKind::Deck => {
            if doc.deleted {
                s.deck.list.retain(|d| d.id != doc.doc);
                if s.deck.open.contains_key(&doc.doc) {
                    close_deck(s, &doc.doc, tx);
                }
            } else {
                if let Some(existing) = s.deck.list.iter_mut().find(|d| d.id == doc.doc) {
                    if !doc.title.is_empty() {
                        existing.title = doc.title.clone();
                    }
                    existing.updated_ms = doc.updated_ms;
                }
                if s.deck.list_loaded {
                    refresh_list(s);
                }
                if s.deck.open.contains_key(&doc.doc) {
                    refresh_detail(s, &doc.doc);
                }
            }
        }
        wire::Event::RpcStream(StreamControl::Lagged(_)) => {
            // Re-sync deck list and any open deck details after a missed global bus window.
            if s.deck.list_loaded {
                refresh_list(s);
            }
            let open_ids: Vec<String> = s.deck.open.keys().cloned().collect();
            for id in open_ids {
                refresh_detail(s, &id);
            }
        }
        _ => {}
    }
}

/// Frozen seam: periodic poll driven by `WakeKey::DECK_REFRESH` (and RPC reconnect detection).
/// Returns `true` ONLY when view-visible Deck state actually mutated.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    // Detect RPC transport reconnect (new connection generation) -> refresh open decks & list.
    let rpc_gen = s.rpc.generation();
    let reconnected = with_store(|st| {
        if rpc_gen != 0 && st.last_rpc_generation != 0 && rpc_gen != st.last_rpc_generation {
            st.last_rpc_generation = rpc_gen;
            true
        } else {
            if st.last_rpc_generation == 0 && rpc_gen != 0 {
                st.last_rpc_generation = rpc_gen;
            }
            false
        }
    });

    if reconnected {
        if s.deck.list_loaded {
            refresh_list(s);
        }
        let open_ids: Vec<String> = s.deck.open.keys().cloned().collect();
        for id in open_ids {
            refresh_detail(s, &id);
        }
        changed = true;
    }

    // Check due refresh timers & reconnect timers ONLY for currently open decks.
    if !s.deck.open.is_empty() {
        let now_ms = wall_now_ms() as i64;
        let open_ids: Vec<String> = s.deck.open.keys().cloned().collect();
        let (due_refresh, due_reconnect) = with_store(|st| {
            let mut to_refresh = Vec::new();
            let mut to_reconnect = Vec::new();
            for id in &open_ids {
                let Some(ex) = st.entries.get_mut(id) else {
                    continue;
                };
                if let Some(next_at) = ex.next_refresh_at_ms
                    && now_ms >= next_at
                {
                    if let Some(secs) = ex.refresh_interval_secs.filter(|&v| v >= MIN_REFRESH_INTERVAL_SECS) {
                        ex.next_refresh_at_ms = Some(now_ms + (secs as i64) * 1_000);
                        to_refresh.push(id.clone());
                    } else {
                        ex.next_refresh_at_ms = None;
                    }
                }
                if let Some(reconn_at) = ex.next_reconnect_at_ms
                    && now_ms >= reconn_at
                {
                    ex.next_reconnect_at_ms = None;
                    to_reconnect.push(id.clone());
                }
            }
            (to_refresh, to_reconnect)
        });

        for id in due_refresh {
            refresh_detail(s, &id);
            changed = true;
        }
        for id in due_reconnect {
            if s.deck.open.contains_key(&id) {
                subscribe_deck(s, &id, tx);
                changed = true;
            }
        }
        rearm_deck_refresh_wake(s, tx);
    } else {
        // Guarantee no stray DECK_REFRESH wake remains armed once all decks close.
        tx.cancel_wake(wake_keys::DECK_REFRESH);
    }

    let was_dirty = with_store(|st| std::mem::take(&mut st.dirty));
    changed || was_dirty
}

/// Arm `WakeKey::DECK_REFRESH` ONLY for open decks that have an active refresh interval
/// or pending stream reconnect; otherwise cancel it immediately.
fn rearm_deck_refresh_wake(s: &State, tx: &mut Tx) {
    if s.deck.open.is_empty() {
        tx.cancel_wake(wake_keys::DECK_REFRESH);
        return;
    }

    let now_ms = wall_now_ms() as i64;
    let soonest_ms = with_store(|st| {
        let mut min_at: Option<i64> = None;
        for id in s.deck.open.keys() {
            let Some(ex) = st.entries.get(id) else {
                continue;
            };
            if ex.refresh_interval_secs.is_some()
                && let Some(at) = ex.next_refresh_at_ms
            {
                min_at = Some(min_at.map_or(at, |m| m.min(at)));
            }
            if let Some(at) = ex.next_reconnect_at_ms {
                min_at = Some(min_at.map_or(at, |m| m.min(at)));
            }
        }
        min_at
    });

    match soonest_ms {
        Some(target_ms) => {
            let delay_ms = (target_ms - now_ms).max(100) as u64;
            tx.wake_after_key(wake_keys::DECK_REFRESH, Duration::from_millis(delay_ms));
        }
        None => {
            tx.cancel_wake(wake_keys::DECK_REFRESH);
        }
    }
}
