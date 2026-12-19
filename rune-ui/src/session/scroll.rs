//! Scroll anchoring, stick-to-bottom state machine, jump-to-message flash,
//! live row entrance tracker, and lookahead window math.
//! Lane: `session-store`.
//! React source: `crates/desktop/ui/src/components/chat/{scroll-anchor,follow,viewport-follow,jump,entrance,lookahead}.ts`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use rune::{Live, ScrollAnchor, Tx};

use crate::app::State;
use crate::bg::wake_keys::SESSION_SCROLL_SETTLE;
use crate::session::citations::key_hash;
use crate::session::rows::row_key;
use crate::session::{ActivityItem, Entry, Row, SessionSlice};

/// Duration a jumped-to row keeps its highlight flash (ms).
pub const JUMP_FLASH_MS: u64 = 1_600;
/// Duration a newly arrived live row keeps its entrance animation class (ms).
pub const LIVE_ENTRANCE_MS: u64 = 240;
/// Debounce delay after the last scroll frame before syncing `active_row` (ms).
pub const SCROLL_SETTLE_MS: u64 = 120;
/// Distance from the bottom edge (pt) considered "at bottom" for stick-to-bottom follow.
pub const FOLLOW_BOTTOM_SLOP_PX: f32 = 24.0;
/// Default overscan row count above/below the viewport (`lookahead.ts`).
pub const DEFAULT_LOOKAHEAD_ROWS: usize = 6;
/// Max pages a jump-to-message will automatically paginate backwards while searching for an entry.
pub const MAX_JUMP_PAGES: u32 = 12;

/// Canonical Rune scroll container key for a session's transcript.
pub fn transcript_scroll_key(session_id: &str) -> String {
    format!("session/{session_id}/transcript/scroll")
}

/// Tracks the last row-key prefix rendered for a session so `El::virtual_rows_prefix_version`
/// is guaranteed to bump whenever any existing prefix key in `0..prev_len` changes (e.g.
/// optimistic user echo `opt-* -> seq-*`, tool-run folding `entry:* -> run:*`, or prompt
/// interleaving), preventing `virtual-append-broken` while staying O(1) on scroll and idle frames.
#[derive(Default)]
struct PrefixGuard {
    initialized: bool,
    last_rows_version: u64,
    last_store_prefix: u64,
    key_hashes: Vec<u64>,
    effective_bump: u64,
}

/// Per-session internal entrance / jump / live-scroll bookkeeping kept outside frozen
/// `TranscriptScrollState`.
#[derive(Default)]
struct ScrollAux {
    /// Entering key -> expiry Unix ms.
    entering_until: BTreeMap<String, u64>,
    /// Keys already seen at the time of last sync (so hydration/prepend never animates).
    known_keys: BTreeSet<String>,
    /// Whether initial hydration has completed for entrance tracking.
    seeded: bool,
    /// Number of backward pages fetched for the current `jump_target`.
    jump_pages_fetched: u32,
    /// Last claimed surface entrance key (e.g. an inline deck/chart card).
    surface_claims: BTreeSet<String>,
    /// Live vertical scroll fraction (`0.0..=1.0`), updated without view commits during scroll.
    live_frac: Option<Live<f32>>,
    /// Live ruler active-pill offset (`[0.0, y_px]`), driven directly from scroll offset.
    live_ruler_offset: Option<Live<[f32; 2]>>,
    /// Total vertical travel (pt) of the ruler active pill (`(tick_count - 1) * tick_pitch`).
    ruler_travel_px: f32,
    /// Latest scroll fraction awaiting `SCROLL_SETTLE_MS` quiet period before syncing `active_row`.
    pending_scroll_frac: Option<f32>,
    /// Unix ms deadline when `pending_scroll_frac` should be committed to `slice.scroll.active_row`.
    scroll_settle_at_ms: u64,
    /// Guard ensuring `virtual_rows_prefix_version` never misses an existing-prefix key mutation.
    prefix_guard: PrefixGuard,
}

static SCROLL_AUX: LazyLock<Mutex<BTreeMap<String, ScrollAux>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Shared per-session `Live<f32>` scroll fraction (`0.0` at top, `1.0` at bottom).
/// Updated inside `on_scroll_offset_state` alongside `Tx::live_only()` so scrolling incurs zero
/// view commits.
pub(crate) fn live_scroll_frac(session_id: &str) -> Live<f32> {
    let mut aux_map = SCROLL_AUX.lock().unwrap();
    let aux = aux_map.entry(session_id.to_owned()).or_default();
    aux.live_frac
        .get_or_insert_with(|| Live::new(1.0))
        .clone()
}

/// Synchronize the ruler's tick geometry with the per-session `Live<[f32; 2]>` thumb offset.
/// When not mid-scroll, keeps the live pill snapped to `active_tick_pos * tick_pitch_px` so
/// headless scenes, initial mount, and click-to-jump align pixel-for-pixel.
pub(crate) fn sync_ruler_metrics(
    session_id: &str,
    tick_count: usize,
    active_tick_pos: usize,
    tick_pitch_px: f32,
) -> Live<[f32; 2]> {
    let max_idx = tick_count.saturating_sub(1);
    let travel_px = max_idx as f32 * tick_pitch_px;
    let target_y = (active_tick_pos.min(max_idx) as f32) * tick_pitch_px;
    let mut aux_map = SCROLL_AUX.lock().unwrap();
    let aux = aux_map.entry(session_id.to_owned()).or_default();
    aux.ruler_travel_px = travel_px;
    if aux.scroll_settle_at_ms == 0 {
        let live = aux
            .live_ruler_offset
            .get_or_insert_with(|| Live::new([0.0, target_y]));
        if (live.get()[1] - target_y).abs() > 0.01 {
            live.snap([0.0, target_y]);
        }
        live.clone()
    } else {
        let frac = aux.live_frac.as_ref().map(Live::get).unwrap_or(1.0);
        let y = (frac * travel_px).clamp(0.0, travel_px);
        let live = aux
            .live_ruler_offset
            .get_or_insert_with(|| Live::new([0.0, y]));
        live.clone()
    }
}

/// Immediately position the live scroll fraction and ruler thumb after an explicit turn jump.
pub(crate) fn set_ruler_active(
    session_id: &str,
    active_tick_pos: usize,
    tick_count: usize,
    tick_pitch_px: f32,
) {
    let max_idx = tick_count.saturating_sub(1);
    let travel_px = max_idx as f32 * tick_pitch_px;
    let clamped_idx = active_tick_pos.min(max_idx);
    let frac = if max_idx > 0 {
        clamped_idx as f32 / max_idx as f32
    } else {
        1.0
    };
    let y = clamped_idx as f32 * tick_pitch_px;
    let mut aux_map = SCROLL_AUX.lock().unwrap();
    let aux = aux_map.entry(session_id.to_owned()).or_default();
    aux.ruler_travel_px = travel_px;
    aux.pending_scroll_frac = None;
    aux.scroll_settle_at_ms = 0;
    aux.live_frac
        .get_or_insert_with(|| Live::new(frac))
        .snap(frac);
    aux.live_ruler_offset
        .get_or_insert_with(|| Live::new([0.0, y]))
        .snap([0.0, y]);
}

/// Snap the live scroll fraction & ruler thumb to the bottom (`1.0`) when pinning to latest.
pub(crate) fn note_pinned_bottom(session_id: &str) {
    let mut aux_map = SCROLL_AUX.lock().unwrap();
    let aux = aux_map.entry(session_id.to_owned()).or_default();
    aux.pending_scroll_frac = None;
    aux.scroll_settle_at_ms = 0;
    aux.live_frac
        .get_or_insert_with(|| Live::new(1.0))
        .snap(1.0);
    let y = aux.ruler_travel_px;
    if let Some(live) = aux.live_ruler_offset.as_ref() {
        live.snap([0.0, y]);
    }
}

/// Record a live scroll offset fraction (`0.0..=1.0`) on every scroll frame without mutating
/// committed view state. Updates `Live<f32>` + `Live<[f32; 2]>` immediately and debounces the
/// `active_row` sync via `SESSION_SCROLL_SETTLE`.
pub(crate) fn note_scroll_progress(session_id: &str, frac: f32, tx: &mut Tx) {
    let frac = frac.clamp(0.0, 1.0);
    let now_ms = crate::composer_meta::money::now_ms();
    let settle_due = now_ms.saturating_add(SCROLL_SETTLE_MS);
    let wait_ms = {
        let mut aux_map = SCROLL_AUX.lock().unwrap();
        let aux = aux_map.entry(session_id.to_owned()).or_default();
        aux.live_frac
            .get_or_insert_with(|| Live::new(frac))
            .set(frac);
        if aux.ruler_travel_px > 0.0 {
            let y = (frac * aux.ruler_travel_px).clamp(0.0, aux.ruler_travel_px);
            aux.live_ruler_offset
                .get_or_insert_with(|| Live::new([0.0, y]))
                .set([0.0, y]);
        }
        aux.pending_scroll_frac = Some(frac);
        aux.scroll_settle_at_ms = settle_due;

        let mut soonest = settle_due;
        if let Some(&earliest_enter) = aux.entering_until.values().min() {
            soonest = soonest.min(earliest_enter);
        }
        soonest.saturating_sub(now_ms).max(16)
    };
    tx.wake_after_key(SESSION_SCROLL_SETTLE, Duration::from_millis(wait_ms));
}

/// Compute a monotonically safe `(store_prefix_version, guard_bump)` token for
/// `El::virtual_rows_prefix_version` + `El::virtual_rows_append_only()`.
///
/// - O(1) fast path whenever `rows_version`, `store_prefix_version`, and `rows.len()` are unchanged.
/// - Preserves an unchanged token across pure tail appends (enabling Rune's O(new_rows) append path).
/// - Automatically bumps `guard_bump` if any existing row key in `0..prev_len` mutated or shrank
///   (e.g. optimistic user echo `opt-* -> seq-*` or tool-run folding `entry:* -> run:*`), guaranteeing
///   `virtual-append-broken` can never fire.
pub(crate) fn effective_prefix_version(
    session_id: &str,
    rows: &[Row],
    rows_version: u64,
    store_prefix_version: u64,
) -> (u64, u64) {
    let mut aux_map = SCROLL_AUX.lock().unwrap();
    let guard = &mut aux_map.entry(session_id.to_owned()).or_default().prefix_guard;

    if guard.initialized
        && guard.last_rows_version == rows_version
        && guard.last_store_prefix == store_prefix_version
        && guard.key_hashes.len() == rows.len()
    {
        return (store_prefix_version, guard.effective_bump);
    }

    if !guard.initialized || guard.last_store_prefix != store_prefix_version {
        guard.key_hashes.clear();
        guard
            .key_hashes
            .extend(rows.iter().map(|r| key_hash(row_key(r))));
        guard.initialized = true;
        guard.last_rows_version = rows_version;
        guard.last_store_prefix = store_prefix_version;
        return (store_prefix_version, guard.effective_bump);
    }

    let prev_len = guard.key_hashes.len();
    if rows.len() < prev_len {
        guard.effective_bump = guard.effective_bump.wrapping_add(1);
        guard.key_hashes.clear();
        guard
            .key_hashes
            .extend(rows.iter().map(|r| key_hash(row_key(r))));
    } else {
        let mut prefix_changed = false;
        for (i, &prev_hash) in guard.key_hashes.iter().enumerate() {
            if key_hash(row_key(&rows[i])) != prev_hash {
                prefix_changed = true;
                break;
            }
        }
        if prefix_changed {
            guard.effective_bump = guard.effective_bump.wrapping_add(1);
            guard.key_hashes.clear();
            guard
                .key_hashes
                .extend(rows.iter().map(|r| key_hash(row_key(r))));
        } else if rows.len() > prev_len {
            guard
                .key_hashes
                .extend(rows[prev_len..].iter().map(|r| key_hash(row_key(r))));
        }
    }

    guard.last_rows_version = rows_version;
    guard.last_store_prefix = store_prefix_version;
    (store_prefix_version, guard.effective_bump)
}

/// Arm `SESSION_SCROLL_SETTLE` if any session currently has pending entrance, flash, or
/// scroll-settle expirations (called after `reduce::on_event` so newly appended live rows arm
/// their entrance-expiry wake immediately).
pub(crate) fn sync_wake(s: &State, tx: &mut Tx) {
    let now_ms = crate::composer_meta::money::now_ms();
    let aux_map = SCROLL_AUX.lock().unwrap();
    let mut soonest_ms: Option<u64> = None;
    let mut note_due = |due: u64| {
        soonest_ms = Some(soonest_ms.map_or(due, |cur| cur.min(due)));
    };

    for (session_id, slice) in &s.session.slices {
        if slice.scroll.flash_key.is_some() && slice.scroll.flash_until_ms > 0 {
            note_due(slice.scroll.flash_until_ms);
        }
        if let Some(aux) = aux_map.get(session_id) {
            if let Some(&min_enter) = aux.entering_until.values().min() {
                note_due(min_enter);
            }
            if aux.scroll_settle_at_ms > 0 {
                note_due(aux.scroll_settle_at_ms);
            }
        }
    }
    drop(aux_map);

    if let Some(due_ms) = soonest_ms {
        let rem_ms = due_ms.saturating_sub(now_ms).max(16);
        tx.wake_after_key(SESSION_SCROLL_SETTLE, Duration::from_millis(rem_ms));
    }
}

/// Request jumping the transcript to `entry_id` (or matching `seq` / row key) and flashing it.
/// Frozen seam signature.
pub fn request_jump(s: &mut State, session_id: &str, entry_id: String, tx: &mut Tx) {
    let now_ms = crate::composer_meta::money::now_ms();
    {
        let mut aux_map = SCROLL_AUX.lock().unwrap();
        let aux = aux_map.entry(session_id.to_owned()).or_default();
        aux.jump_pages_fetched = 0;
    }

    let needs_page = {
        let slice = crate::session::store::slice_mut(s, session_id);
        slice.scroll.pinned_bottom = false;
        slice.scroll.jump_target = Some(entry_id.clone());

        if try_execute_jump(slice, session_id, &entry_id, now_ms, tx) {
            return;
        }
        slice.has_more && !slice.loading_older
    };

    // Target not in loaded window yet: load an older page if available.
    if needs_page {
        {
            let mut aux_map = SCROLL_AUX.lock().unwrap();
            let aux = aux_map.entry(session_id.to_owned()).or_default();
            aux.jump_pages_fetched = 1;
        }
        crate::session::store::load_earlier(s, session_id);
    }
}

/// Resolve a pending `jump_target` inside `slice` if the entry is present.
/// Returns `true` when resolved (single-shot smooth glide + flash armed + `jump_target` cleared).
pub fn try_execute_jump(
    slice: &mut SessionSlice,
    session_id: &str,
    target: &str,
    now_ms: u64,
    tx: &mut Tx,
) -> bool {
    let Some(hit) = find_row_for_entry(&slice.entries, &slice.rows, target) else {
        return false;
    };

    // Expand any enclosing collapsed Run / Activity group so the target entry is visible (`jump.ts`).
    for expand_key in hit.expand_keys {
        slice.expanded_keys.insert(expand_key);
    }

    slice.scroll.active_row = hit.row_index;
    slice.scroll.pinned_bottom = false;
    slice.scroll.jump_target = None;
    slice.scroll.flash_key = Some(hit.row_key.clone());
    slice.scroll.flash_until_ms = now_ms.saturating_add(JUMP_FLASH_MS);

    let frac = if slice.rows.len() > 1 {
        (hit.row_index as f32 / (slice.rows.len() - 1) as f32).clamp(0.0, 1.0)
    } else {
        1.0
    };
    {
        let mut aux_map = SCROLL_AUX.lock().unwrap();
        let aux = aux_map.entry(session_id.to_owned()).or_default();
        aux.pending_scroll_frac = None;
        aux.scroll_settle_at_ms = 0;
        aux.live_frac
            .get_or_insert_with(|| Live::new(frac))
            .snap(frac);
    }

    let scroll_key = transcript_scroll_key(session_id);
    tx.release_stick_bottom(&scroll_key);
    tx.scroll_center_in(scroll_key, hit.row_key);
    tx.wake_after_key(SESSION_SCROLL_SETTLE, Duration::from_millis(JUMP_FLASH_MS));
    true
}

/// Advance scroll timers (flash expiration, entrance key expiration, debounced scroll-stop
/// `active_row` sync) and resolve deferred jumps.
/// Returns `true` ONLY when visible state changed so idle windows draw nothing.
/// Arms `SESSION_SCROLL_SETTLE` only while expirations are pending, and cancels it when idle.
/// Frozen seam signature.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let _ = now;
    let now_ms = crate::composer_meta::money::now_ms();
    let mut changed = false;
    let mut sessions_needing_page: Vec<String> = Vec::new();
    let mut soonest_ms: Option<u64> = None;
    let mut note_due = |due: u64| {
        soonest_ms = Some(soonest_ms.map_or(due, |cur| cur.min(due)));
    };

    let mut aux_map = SCROLL_AUX.lock().unwrap();

    for (session_id, slice) in &mut s.session.slices {
        // 1. Expire jump flash highlight.
        if slice.scroll.flash_key.is_some() && slice.scroll.flash_until_ms > 0 {
            if now_ms >= slice.scroll.flash_until_ms {
                slice.scroll.flash_key = None;
                slice.scroll.flash_until_ms = 0;
                changed = true;
            } else {
                note_due(slice.scroll.flash_until_ms);
            }
        }

        // 2. Expire live row entrance keys and commit debounced scroll-stop `active_row`.
        if let Some(aux) = aux_map.get_mut(session_id) {
            if !aux.entering_until.is_empty() {
                let expired: Vec<String> = aux
                    .entering_until
                    .iter()
                    .filter(|(_, until)| now_ms >= **until)
                    .map(|(k, _)| k.clone())
                    .collect();
                if !expired.is_empty() {
                    for k in expired {
                        aux.entering_until.remove(&k);
                        if slice.scroll.entering_keys.remove(&k) {
                            changed = true;
                        }
                    }
                }
                if let Some(&min_enter) = aux.entering_until.values().min() {
                    note_due(min_enter);
                }
            }

            if aux.scroll_settle_at_ms > 0 {
                if now_ms >= aux.scroll_settle_at_ms {
                    aux.scroll_settle_at_ms = 0;
                    if let Some(frac) = aux.pending_scroll_frac.take()
                        && !slice.rows.is_empty()
                    {
                        let next_active =
                            ((slice.rows.len() - 1) as f32 * frac).round() as usize;
                        if slice.scroll.active_row != next_active {
                            slice.scroll.active_row = next_active;
                            changed = true;
                        }
                    }
                } else {
                    note_due(aux.scroll_settle_at_ms);
                }
            }
        }

        // 3. Resolve deferred jump target after pagination completes.
        if let Some(target) = slice.scroll.jump_target.clone() {
            // Temporarily release `SCROLL_AUX` while `try_execute_jump` updates live scroll state.
            drop(aux_map);
            let resolved = try_execute_jump(slice, session_id, &target, now_ms, tx);
            aux_map = SCROLL_AUX.lock().unwrap();
            if resolved {
                if slice.scroll.flash_until_ms > 0 {
                    note_due(slice.scroll.flash_until_ms);
                }
                changed = true;
            } else if slice.has_more && !slice.loading_older {
                let aux = aux_map.entry(session_id.clone()).or_default();
                if aux.jump_pages_fetched < MAX_JUMP_PAGES {
                    aux.jump_pages_fetched += 1;
                    sessions_needing_page.push(session_id.clone());
                } else {
                    // Exhausted page budget: give up cleanly.
                    slice.scroll.jump_target = None;
                    changed = true;
                }
            } else if !slice.has_more && !slice.loading_older && slice.loaded {
                // Reached beginning of history without finding target.
                slice.scroll.jump_target = None;
                changed = true;
            }
        }

        // 4. Apply any saved prepend scroll anchor once rows have settled.
        if let Some(anchor) = slice.scroll.saved_anchor.take() {
            tx.scroll_to_anchor(anchor);
            changed = true;
        }
    }

    drop(aux_map);

    if let Some(due_ms) = soonest_ms {
        let rem_ms = due_ms.saturating_sub(now_ms).max(16);
        tx.wake_after_key(SESSION_SCROLL_SETTLE, Duration::from_millis(rem_ms));
    } else {
        tx.cancel_wake(SESSION_SCROLL_SETTLE);
    }

    for sid in sessions_needing_page {
        crate::session::store::load_earlier(s, &sid);
    }

    changed
}

// ---------------------------------------------------------------------------
// Stick-to-bottom & anchor helpers (`follow.ts`, `viewport-follow.ts`)
// ---------------------------------------------------------------------------

/// Pin the transcript to the bottom and scroll to the latest row.
pub fn request_follow_bottom(s: &mut State, session_id: &str, instant: bool, tx: &mut Tx) {
    let slice = crate::session::store::slice_mut(s, session_id);
    slice.scroll.pinned_bottom = true;
    slice.scroll.jump_target = None;
    note_pinned_bottom(session_id);
    let key = transcript_scroll_key(session_id);
    if instant {
        tx.scroll_to_bottom_instant(key);
    } else {
        tx.scroll_to_bottom(key);
    }
}

/// Handle Rune's `.on_at_bottom(|s, at, _| ...)` callback from the transcript scroll container.
pub fn on_at_bottom_changed(s: &mut State, session_id: &str, at_bottom: bool) {
    let slice = crate::session::store::slice_mut(s, session_id);
    slice.scroll.pinned_bottom = at_bottom;
}

/// Save a `ScrollAnchor` before prepending older history rows so the viewport stays rock-steady.
pub fn save_prepend_anchor(s: &mut State, session_id: &str, anchor: ScrollAnchor) {
    let slice = crate::session::store::slice_mut(s, session_id);
    slice.scroll.saved_anchor = Some(anchor);
}

/// Immediately restore a saved prepend anchor (or no-op if none was saved).
pub fn restore_prepend_anchor(s: &mut State, session_id: &str, tx: &mut Tx) {
    let slice = crate::session::store::slice_mut(s, session_id);
    if let Some(anchor) = slice.scroll.saved_anchor.take() {
        tx.scroll_to_anchor(anchor);
    }
}

/// Mark a session's entrance tracker as seeded with the current rows (used after initial load or prepend
/// so existing/historical rows do NOT play live entrance animations).
pub fn seed_entrance_keys(session_id: &str, rows: &[Row]) {
    let mut aux_map = SCROLL_AUX.lock().unwrap();
    let aux = aux_map.entry(session_id.to_owned()).or_default();
    aux.known_keys.clear();
    for r in rows {
        aux.known_keys.insert(row_key(r).to_owned());
    }
    aux.seeded = true;
}

/// Sync live row additions into `slice.scroll.entering_keys` (`entrance.ts` `LiveRowTracker`).
/// Call after appending live entries; skips animation if not yet seeded (hydration).
pub fn note_live_rows(slice: &mut SessionSlice, now_ms: u64) {
    let mut aux_map = SCROLL_AUX.lock().unwrap();
    let aux = aux_map.entry(slice.id.clone()).or_default();
    if !aux.seeded {
        for r in &slice.rows {
            aux.known_keys.insert(row_key(r).to_owned());
        }
        aux.seeded = true;
        return;
    }

    let expiry = now_ms.saturating_add(LIVE_ENTRANCE_MS);
    for r in &slice.rows {
        let k = row_key(r);
        if aux.known_keys.insert(k.to_owned()) {
            aux.entering_until.insert(k.to_owned(), expiry);
            slice.scroll.entering_keys.insert(k.to_owned());
        }
    }
}

/// Remove a single key from the entering set early (e.g. animation finished).
pub fn finish_entrance(slice: &mut SessionSlice, key: &str) {
    slice.scroll.entering_keys.remove(key);
    let mut aux_map = SCROLL_AUX.lock().unwrap();
    if let Some(aux) = aux_map.get_mut(&slice.id) {
        aux.entering_until.remove(key);
    }
}

/// Claim a one-shot surface entrance animation for an inline card (`entrance.ts` `claimSurfaceEntrance`).
pub fn claim_surface_entrance(session_id: &str, key: &str) -> bool {
    let mut aux_map = SCROLL_AUX.lock().unwrap();
    let aux = aux_map.entry(session_id.to_owned()).or_default();
    aux.surface_claims.insert(key.to_owned())
}

/// Drop auxiliary scroll tracking when a session is unloaded or deleted.
pub fn clear_session_scroll(session_id: &str) {
    let mut aux_map = SCROLL_AUX.lock().unwrap();
    aux_map.remove(session_id);
}

// ---------------------------------------------------------------------------
// Jump lookup (`jump.ts`)
// ---------------------------------------------------------------------------

/// Result of locating an entry or row key inside `slice.rows`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JumpHit {
    pub row_index: usize,
    pub row_key: String,
    /// Keys of collapsed enclosing containers (`Row::Run` / `Row::Activity`) to expand.
    pub expand_keys: Vec<String>,
}

/// Find the `Row` containing `target` (matches entry `id`, `seq` decimal string, `call_id`, or `Row` key).
pub fn find_row_for_entry(entries: &[Entry], rows: &[Row], target: &str) -> Option<JumpHit> {
    let matches_entry = |idx: usize| -> bool {
        let Some(e) = entries.get(idx) else {
            return false;
        };
        if e.id == target {
            return true;
        }
        if let Some(seq) = e.seq {
            if seq.to_string() == target {
                return true;
            }
        }
        if let crate::session::EntryKind::Tool { call_id, .. } = &e.kind {
            if call_id == target {
                return true;
            }
        }
        false
    };

    for (row_idx, row) in rows.iter().enumerate() {
        let rk = row_key(row);
        if rk == target {
            return Some(JumpHit {
                row_index: row_idx,
                row_key: rk.to_owned(),
                expand_keys: Vec::new(),
            });
        }
        match row {
            Row::Entry { key, entry_idx, .. } => {
                if matches_entry(*entry_idx) {
                    return Some(JumpHit {
                        row_index: row_idx,
                        row_key: key.clone(),
                        expand_keys: Vec::new(),
                    });
                }
            }
            Row::Run {
                key,
                entry_indices,
                ..
            } => {
                if entry_indices.iter().any(|&idx| matches_entry(idx)) {
                    return Some(JumpHit {
                        row_index: row_idx,
                        row_key: key.clone(),
                        expand_keys: vec![key.clone()],
                    });
                }
            }
            Row::Activity { key, items, .. } => {
                for item in items {
                    match item {
                        ActivityItem::Single(idx) => {
                            if matches_entry(*idx) {
                                return Some(JumpHit {
                                    row_index: row_idx,
                                    row_key: key.clone(),
                                    expand_keys: vec![key.clone()],
                                });
                            }
                        }
                        ActivityItem::Run(indices) => {
                            if indices.iter().any(|&idx| matches_entry(idx)) {
                                let run_key = indices
                                    .first()
                                    .and_then(|&i| entries.get(i))
                                    .map(|e| format!("run:{}", e.id));
                                let mut expand = vec![key.clone()];
                                if let Some(rk2) = run_key {
                                    expand.push(rk2);
                                }
                                return Some(JumpHit {
                                    row_index: row_idx,
                                    row_key: key.clone(),
                                    expand_keys: expand,
                                });
                            }
                        }
                    }
                }
            }
            Row::Prompt { key, prompt, .. } => {
                if prompt.id == target || prompt.call_id.as_deref() == Some(target) {
                    return Some(JumpHit {
                        row_index: row_idx,
                        row_key: key.clone(),
                        expand_keys: Vec::new(),
                    });
                }
            }
            Row::Group { key, group_id } if group_id == target => {
                return Some(JumpHit {
                    row_index: row_idx,
                    row_key: key.clone(),
                    expand_keys: Vec::new(),
                });
            }
            Row::Batch { key, batch_id } if batch_id == target => {
                return Some(JumpHit {
                    row_index: row_idx,
                    row_key: key.clone(),
                    expand_keys: Vec::new(),
                });
            }
            Row::Form { key, form_id, .. } if form_id == target => {
                return Some(JumpHit {
                    row_index: row_idx,
                    row_key: key.clone(),
                    expand_keys: Vec::new(),
                });
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Pure scroll-anchor & follow math (`scroll-anchor.ts`, `follow.ts`, `viewport-follow.ts`, `lookahead.ts`)
// ---------------------------------------------------------------------------

/// Scroll-anchor state machine mirroring `components/chat/scroll-anchor.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorMode {
    FollowBottom,
    Anchored,
    Free,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollMetrics {
    pub scroll_top: f32,
    pub scroll_height: f32,
    pub client_height: f32,
}

impl ScrollMetrics {
    pub fn distance_from_bottom(self) -> f32 {
        (self.scroll_height - self.client_height - self.scroll_top).max(0.0)
    }

    pub fn is_at_bottom(self) -> bool {
        self.distance_from_bottom() <= FOLLOW_BOTTOM_SLOP_PX
    }
}

/// Compute whether content growth should auto-follow the bottom (`follow.ts`).
pub fn should_follow_content(pinned_bottom: bool, metrics: ScrollMetrics) -> bool {
    pinned_bottom || metrics.is_at_bottom()
}

/// Compute adjusted `scroll_top` when viewport height shrinks/grows while pinned (`viewport-follow.ts`).
pub fn follow_viewport_offset(
    pinned_bottom: bool,
    prev: ScrollMetrics,
    next: ScrollMetrics,
) -> Option<f32> {
    if pinned_bottom || prev.is_at_bottom() {
        Some((next.scroll_height - next.client_height).max(0.0))
    } else {
        None
    }
}

/// Compute lookahead row index range `[start, end)` around a visible window (`lookahead.ts`).
pub fn lookahead_window(
    visible_start: usize,
    visible_end: usize,
    total_rows: usize,
    overscan: usize,
) -> (usize, usize) {
    if total_rows == 0 {
        return (0, 0);
    }
    let start = visible_start.saturating_sub(overscan);
    let end = visible_end.saturating_add(overscan).min(total_rows);
    (start, end)
}
