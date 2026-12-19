//! Scroll anchoring, stick-to-bottom state machine, jump-to-message flash,
//! live row entrance tracker, and lookahead window math.
//! Lane: `session-store`.
//! React source: `crates/desktop/ui/src/components/chat/{scroll-anchor,follow,viewport-follow,jump,entrance,lookahead}.ts`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{LazyLock, Mutex};

use rune::{ScrollAnchor, Tx};

use crate::app::State;
use crate::session::rows::row_key;
use crate::session::{ActivityItem, Entry, Row, SessionSlice};

/// Duration a jumped-to row keeps its highlight flash (ms).
pub const JUMP_FLASH_MS: u64 = 1_600;
/// Duration a newly arrived live row keeps its entrance animation class (ms).
pub const LIVE_ENTRANCE_MS: u64 = 240;
/// Distance from the bottom edge (pt) considered "at bottom" for stick-to-bottom follow.
pub const FOLLOW_BOTTOM_SLOP_PX: f32 = 24.0;
/// Default overscan row count above/below the viewport (`lookahead.ts`).
pub const DEFAULT_LOOKAHEAD_ROWS: usize = 6;
/// Max pages a jump-to-message will automatically paginate backwards while searching for an entry.
pub const MAX_JUMP_PAGES: u32 = 12;

/// Canonical Rune scroll container key for a session's transcript.
pub fn transcript_scroll_key(session_id: &str) -> String {
    format!("transcript:{session_id}")
}

/// Per-session internal entrance / jump bookkeeping kept outside frozen `TranscriptScrollState`.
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
}

static SCROLL_AUX: LazyLock<Mutex<BTreeMap<String, ScrollAux>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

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
/// Returns `true` when resolved (scrolled + flash armed + `jump_target` cleared).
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

    tx.scroll_center_in(transcript_scroll_key(session_id), hit.row_key);
    true
}

/// Advance scroll timers (flash expiration, entrance key expiration) and resolve deferred jumps.
/// Returns `true` ONLY when visible state changed so idle windows draw nothing.
/// Frozen seam signature.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let _ = now;
    let now_ms = crate::composer_meta::money::now_ms();
    let mut changed = false;
    let mut sessions_needing_page: Vec<String> = Vec::new();

    let mut aux_map = SCROLL_AUX.lock().unwrap();

    for (session_id, slice) in &mut s.session.slices {
        // 1. Expire jump flash highlight.
        if slice.scroll.flash_key.is_some()
            && slice.scroll.flash_until_ms > 0
            && now_ms >= slice.scroll.flash_until_ms
        {
            slice.scroll.flash_key = None;
            slice.scroll.flash_until_ms = 0;
            changed = true;
        }

        // 2. Expire live row entrance keys.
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
            }
        }

        // 3. Resolve deferred jump target after pagination completes.
        if let Some(target) = slice.scroll.jump_target.clone() {
            if try_execute_jump(slice, session_id, &target, now_ms, tx) {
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
