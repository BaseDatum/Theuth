//! Session slice store, history pagination (`load_session`), freshness guards,
//! row rebuilding, and LRU session pinning.
//! Lane: `session-store`.
//! React source: `crates/desktop/ui/src/store/sessions.ts`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{LazyLock, Mutex};

use serde_json::Value;

use crate::app::State;
use crate::session::rows::{BuildRowsOptions, build_rows_with_options};
use crate::session::{
    Entry, EntryKind, PendingApproval, PendingAsk, PendingElementForm, PendingSecret,
    SessionActivity, SessionSlice, TodoItem,
};
use crate::wire::methods::{ListArtifacts, LoadSession};
use crate::wire::types::{
    AgentStatus2, Artifact, Loaded, QueuedInput, SessionKind, TodoSnapshot,
};

/// Default number of history entries requested per `load_session` page.
pub const PAGE_SIZE: u32 = 80;
/// Maximum number of non-pinned idle sessions retained in memory (`sessions.ts` LRU).
pub const MAX_CACHED_SESSIONS: usize = 16;

/// Auxiliary per-session metadata from `Loaded` that lives outside frozen `SessionSlice`.
#[derive(Clone, Debug, Default)]
pub struct SessionMeta {
    pub context_editable: bool,
    pub context_reason: Option<String>,
    pub context_revision: String,
    pub context_estimate: Option<u32>,
    pub context_size: Option<u32>,
    pub effort: Option<String>,
    pub harness_model: Option<String>,
    pub agent: Option<String>,
    pub parent: Option<String>,
    pub name: Option<String>,
    pub skills: Vec<String>,
    pub undone: u32,
    pub todo_version: u64,
    pub queued: Vec<QueuedInput>,
    pub artifacts: BTreeMap<String, Artifact>,
    pub live_turn: Option<String>,
    pub compacting: bool,
    pub harvesting: bool,
    pub inputs_parked: u32,
}

#[derive(Default)]
struct StoreAux {
    meta: BTreeMap<String, SessionMeta>,
    /// Sessions with an initial `load_session` request currently in flight (session_id -> request seq).
    initial_inflight: BTreeMap<String, u64>,
    /// Sessions with a `load_earlier` request currently in flight (session_id -> request seq).
    older_inflight: BTreeMap<String, u64>,
    /// Monotonic request counter for fencing overlapping `load_session` replies.
    req_seq: u64,
    /// Echo-skip queue per session: texts optimistically pushed by the composer (`sessions.ts` `sent`).
    sent: BTreeMap<String, VecDeque<String>>,
    /// Pinned session IDs (open in panes) that LRU eviction must not drop.
    pinned: BTreeSet<String>,
    /// LRU access timestamps (Unix ms) per session.
    last_touched: BTreeMap<String, u64>,
    /// Monotonic local entry id generator for live/synthesized entries.
    next_local_id: u64,
}

static STORE_AUX: LazyLock<Mutex<StoreAux>> = LazyLock::new(|| Mutex::new(StoreAux::default()));

/// Generate a unique local entry id for live/synthesized transcript entries.
pub fn next_entry_id(prefix: &str) -> String {
    let mut aux = STORE_AUX.lock().unwrap();
    aux.next_local_id += 1;
    format!("{prefix}-{}", aux.next_local_id)
}

/// Ensure the session slice exists in `s.session.slices`.
/// Frozen seam signature.
pub fn slice_mut<'a>(s: &'a mut State, session_id: &str) -> &'a mut SessionSlice {
    s.session
        .slices
        .entry(session_id.to_owned())
        .or_insert_with(|| SessionSlice {
            id: session_id.to_owned(),
            scroll: crate::session::TranscriptScrollState {
                pinned_bottom: true,
                ..Default::default()
            },
            ..SessionSlice::default()
        })
}

/// Toggle collapsed/expanded state for a row or card key (e.g. `run:...`, `activity:...`, `entry:...`).
/// Frozen seam signature.
pub fn toggle_expanded(s: &mut State, session_id: &str, key: &str) {
    let slice = slice_mut(s, session_id);
    if !slice.expanded_keys.remove(key) {
        slice.expanded_keys.insert(key.to_owned());
    }
    slice.rows_version = slice.rows_version.wrapping_add(1);
}

/// Load the initial page for `session_id` via `LoadSession` RPC if not yet loaded and not already in flight.
/// Frozen seam signature.
pub fn ensure_loaded(s: &mut State, session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    touch_session(session_id);

    let already_loaded = s
        .session
        .slices
        .get(session_id)
        .is_some_and(|sl| sl.loaded);
    if already_loaded {
        return;
    }

    let req_seq = {
        let mut aux = STORE_AUX.lock().unwrap();
        if aux.initial_inflight.contains_key(session_id) {
            return;
        }
        aux.req_seq += 1;
        let seq = aux.req_seq;
        aux.initial_inflight.insert(session_id.to_owned(), seq);
        seq
    };

    // Ensure slice exists immediately with default pinned_bottom = true and any sidebar summary title/model.
    seed_slice_from_sidebar(s, session_id);
    let sid = session_id.to_owned();
    let sid_cb = sid.clone();

    s.rpc.call::<LoadSession>(
        (sid.clone(), None, Some(PAGE_SIZE), None),
        move |s, res, _tx| {
            let is_current = {
                let mut aux = STORE_AUX.lock().unwrap();
                let ok = aux.initial_inflight.get(&sid_cb).copied() == Some(req_seq);
                if ok {
                    aux.initial_inflight.remove(&sid_cb);
                }
                ok
            };
            if !is_current {
                return;
            }
            match res {
                Ok(loaded) => {
                    apply_initial_loaded(s, &sid_cb, loaded, false);
                    fetch_session_artifacts(s, &sid_cb);
                }
                Err(_) => {
                    let slice = slice_mut(s, &sid_cb);
                    slice.unreachable = true;
                }
            }
        },
    );
}

/// Fetch the next older page before `slice.first_seq` via `LoadSession` with a `freshness` guard
/// so stale pages after compaction or context removal are silently dropped.
/// Frozen seam signature.
pub fn load_earlier(s: &mut State, session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    let (before_seq, expected_freshness) = {
        let Some(slice) = s.session.slices.get_mut(session_id) else {
            return;
        };
        if !slice.loaded || !slice.has_more || slice.loading_older {
            return;
        }
        let Some(first) = slice.first_seq else {
            slice.has_more = false;
            return;
        };
        slice.loading_older = true;
        (first, slice.freshness)
    };

    let req_seq = {
        let mut aux = STORE_AUX.lock().unwrap();
        aux.req_seq += 1;
        let seq = aux.req_seq;
        aux.older_inflight.insert(session_id.to_owned(), seq);
        seq
    };

    let sid = session_id.to_owned();
    let sid_cb = sid.clone();

    s.rpc.call::<LoadSession>(
        (sid, Some(before_seq), Some(PAGE_SIZE), None),
        move |s, res, _tx| {
            let is_current = {
                let mut aux = STORE_AUX.lock().unwrap();
                let ok = aux.older_inflight.get(&sid_cb).copied() == Some(req_seq);
                if ok {
                    aux.older_inflight.remove(&sid_cb);
                }
                ok
            };
            if !is_current {
                return;
            }

            let Some(slice) = s.session.slices.get_mut(&sid_cb) else {
                return;
            };
            slice.loading_older = false;

            // Freshness guard: drop stale page if compaction / context-removal / rewind happened while in flight.
            if slice.freshness != expected_freshness {
                return;
            }

            if let Ok(loaded) = res {
                apply_prepended_page(s, &sid_cb, loaded);
            }
        },
    );
}

/// Reload the latest page of a session after compaction, context removal, undo/redo, or reconnect.
/// Increments `freshness` so any in-flight `load_earlier` response is dropped.
pub fn reload_session(s: &mut State, session_id: &str, settled_only: bool) {
    if session_id.is_empty() {
        return;
    }
    let freshness = {
        let slice = slice_mut(s, session_id);
        bump_freshness(slice);
        slice.loading_older = false;
        slice.freshness
    };

    let req_seq = {
        let mut aux = STORE_AUX.lock().unwrap();
        aux.req_seq += 1;
        let seq = aux.req_seq;
        aux.initial_inflight.insert(session_id.to_owned(), seq);
        aux.older_inflight.remove(session_id);
        seq
    };

    let sid = session_id.to_owned();
    let sid_cb = sid.clone();

    s.rpc.call::<LoadSession>(
        (sid, None, Some(PAGE_SIZE), if settled_only { Some(true) } else { None }),
        move |s, res, _tx| {
            let is_current = {
                let mut aux = STORE_AUX.lock().unwrap();
                let ok = aux.initial_inflight.get(&sid_cb).copied() == Some(req_seq);
                if ok {
                    aux.initial_inflight.remove(&sid_cb);
                }
                ok
            };
            if !is_current {
                return;
            }
            let current_freshness = s
                .session
                .slices
                .get(&sid_cb)
                .map(|sl| sl.freshness)
                .unwrap_or(0);
            if current_freshness != freshness {
                return;
            }
            if let Ok(loaded) = res {
                // If `settled_only` was requested and engine returned `settled: false`, skip replacing live state.
                if settled_only && !loaded.settled {
                    return;
                }
                apply_initial_loaded(s, &sid_cb, loaded, true);
                fetch_session_artifacts(s, &sid_cb);
            }
        },
    );
}

/// Increment `slice.freshness` to invalidate any in-flight pagination pages.
pub fn bump_freshness(slice: &mut SessionSlice) {
    slice.freshness = slice.freshness.wrapping_add(1);
}

// ---------------------------------------------------------------------------
// History application & row rebuilding
// ---------------------------------------------------------------------------

fn seed_slice_from_sidebar(s: &mut State, session_id: &str) {
    let summary = s
        .sidebar
        .store
        .sessions
        .iter()
        .find(|x| x.id == session_id)
        .cloned();
    let slice = slice_mut(s, session_id);
    if let Some(sum) = summary {
        if slice.title.is_empty() {
            slice.title = sum.title;
        }
        if slice.project.is_none() {
            slice.project = sum.project;
        }
        if slice.model.is_none() {
            slice.model = Some(sum.model);
        }
    }
}

pub(crate) fn apply_initial_loaded(s: &mut State, session_id: &str, loaded: Loaded, is_reload: bool) {
    let mut entries = crate::session::reduce::from_history_page(&loaded.history);
    crate::session::reduce::fold_cells(&mut entries);
    if !loaded.running {
        crate::session::reduce::interrupt_dangling(&mut entries);
    }

    // Apply any already-known artifacts onto matching tool cards.
    {
        let aux = STORE_AUX.lock().unwrap();
        if let Some(meta) = aux.meta.get(session_id) {
            attach_artifacts_to_entries(&mut entries, &meta.artifacts);
        }
    }

    // Update auxiliary metadata.
    {
        let mut aux = STORE_AUX.lock().unwrap();
        let meta = aux.meta.entry(session_id.to_owned()).or_default();
        meta.context_editable = loaded.context_editable;
        meta.context_reason = loaded.context_reason.clone();
        meta.context_revision = loaded.context_revision.clone();
        meta.context_estimate = loaded.context_estimate;
        meta.context_size = loaded.context_size;
        meta.effort = loaded.effort.clone();
        meta.harness_model = loaded.harness_model.clone();
        meta.agent = loaded.agent.clone();
        meta.parent = loaded.parent.clone();
        meta.name = loaded.name.clone();
        meta.skills = loaded.skills.clone();
        meta.undone = loaded.undone;
        meta.queued = loaded.queued.clone();
        meta.compacting = false;
    }

    // Update `SessionSlice` fields.
    {
        let slice = slice_mut(s, session_id);
        slice.loaded = true;
        slice.loading_older = false;
        slice.unreachable = false;
        slice.has_more = loaded.more;
        slice.first_seq = loaded.first_seq;
        slice.running = loaded.running;
        slice.model = Some(
            loaded
                .harness_model
                .clone()
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| loaded.model.clone()),
        );
        if loaded.project.is_some() {
            slice.project = loaded.project.clone();
        }
        slice.read_only = loaded.kind == SessionKind::Observed;
        slice.resume_available = loaded.resume.is_some();
        slice.activity = if loaded.running {
            SessionActivity::Thinking
        } else {
            SessionActivity::Idle
        };

        // If reloading while a live turn is streaming, preserve any unstored trailing streaming entries
        // whose seq is None after the last loaded entry.
        if is_reload && loaded.running {
            let mut trailing: Vec<Entry> = Vec::new();
            for e in slice.entries.iter().rev() {
                if e.seq.is_some() {
                    break;
                }
                if matches!(
                    &e.kind,
                    EntryKind::Assistant { streaming: true, .. }
                        | EntryKind::Reasoning { streaming: true, .. }
                        | EntryKind::Tool {
                            status: crate::session::ToolStatus::Running,
                            ..
                        }
                ) {
                    trailing.push(e.clone());
                } else {
                    break;
                }
            }
            trailing.reverse();
            entries.extend(trailing);
        }

        slice.entries = entries;
        if let Some(snap) = loaded.todos {
            apply_todo_snapshot(slice, session_id, snap);
        }
    }

    // Initial load or reload replaces the prefix: bump BOTH `rows_version` and `prefix_version`.
    rebuild_rows(s, session_id, true);

    // Seed entrance tracker so historical rows never animate in on initial load / reload.
    if let Some(slice) = s.session.slices.get(session_id) {
        crate::session::scroll::seed_entrance_keys(session_id, &slice.rows);
    }

    evict_lru_sessions(s, session_id);
}

fn apply_prepended_page(s: &mut State, session_id: &str, loaded: Loaded) {
    let mut older = crate::session::reduce::from_history_page(&loaded.history);
    crate::session::reduce::fold_cells(&mut older);

    {
        let aux = STORE_AUX.lock().unwrap();
        if let Some(meta) = aux.meta.get(session_id) {
            attach_artifacts_to_entries(&mut older, &meta.artifacts);
        }
    }

    {
        let Some(slice) = s.session.slices.get_mut(session_id) else {
            return;
        };

        // Deduplicate by `seq` against already-loaded entries so boundary overlaps never duplicate.
        let existing_seqs: BTreeSet<i64> = slice.entries.iter().filter_map(|e| e.seq).collect();
        let existing_call_ids: BTreeSet<String> = slice
            .entries
            .iter()
            .filter_map(|e| match &e.kind {
                EntryKind::Tool { call_id, .. } if !call_id.is_empty() => Some(call_id.clone()),
                _ => None,
            })
            .collect();

        older.retain(|e| {
            if let Some(seq) = e.seq {
                if existing_seqs.contains(&seq) {
                    return false;
                }
            }
            if let EntryKind::Tool { call_id, .. } = &e.kind {
                if !call_id.is_empty() && existing_call_ids.contains(call_id) {
                    return false;
                }
            }
            true
        });

        let mut combined = Vec::with_capacity(older.len() + slice.entries.len());
        combined.extend(older);
        combined.append(&mut slice.entries);
        slice.entries = combined;

        if loaded.first_seq.is_some() {
            slice.first_seq = loaded.first_seq;
        }
        slice.has_more = loaded.more;
        slice.loading_older = false;
    }

    // Prepending older pages MUST bump `prefix_version` AND `rows_version`.
    rebuild_rows(s, session_id, true);

    // Seed entrance tracker so prepended historical rows do not trigger live entrance animations.
    if let Some(slice) = s.session.slices.get(session_id) {
        crate::session::scroll::seed_entrance_keys(session_id, &slice.rows);
    }
}

/// Rebuild `slice.rows` for `session_id` from `slice.entries` and all relevant pending prompts.
///
/// - Always increments `slice.rows_version`.
/// - Increments `slice.prefix_version` ONLY when `bump_prefix` is `true` (prepends, reloads,
///   context removal, truncation, or mutations to earlier entries — NEVER on tail append/streaming).
pub fn rebuild_rows(s: &mut State, session_id: &str, bump_prefix: bool) {
    let now_ms = crate::composer_meta::money::now_ms();

    // Collect direct/descendant child sessions & their display names from sidebar index in O(k).
    let mut child_names: BTreeMap<String, String> = BTreeMap::new();
    let mut subtree_ids: BTreeSet<String> = BTreeSet::new();
    subtree_ids.insert(session_id.to_owned());

    if s.sidebar.store.index.len() == s.sidebar.store.sessions.len() {
        for desc_id in s.sidebar.store.index.all_descendants(session_id) {
            if subtree_ids.insert(desc_id.to_owned())
                && let Some(sum) = s
                    .sidebar
                    .store
                    .index
                    .get(desc_id, &s.sidebar.store.sessions)
            {
                let label = sum
                    .name
                    .clone()
                    .or_else(|| (!sum.title.is_empty()).then(|| sum.title.clone()))
                    .unwrap_or_else(|| sum.id.chars().take(8).collect());
                child_names.insert(sum.id.clone(), label);
            }
        }
    } else {
        // Fallback when scenes populate `sessions` directly without rebuilding the index.
        loop {
            let before = subtree_ids.len();
            for sum in &s.sidebar.store.sessions {
                if let Some(parent) = sum.parent.as_deref() {
                    if subtree_ids.contains(parent) && subtree_ids.insert(sum.id.clone()) {
                        let label = sum
                            .name
                            .clone()
                            .or_else(|| (!sum.title.is_empty()).then(|| sum.title.clone()))
                            .unwrap_or_else(|| sum.id.chars().take(8).collect());
                        child_names.insert(sum.id.clone(), label);
                    }
                }
            }
            if subtree_ids.len() == before {
                break;
            }
        }
    }

    // Collect matching pending prompts (own session + subtree subagents + global unlocks).
    let approvals: Vec<PendingApproval> = s
        .session
        .approvals
        .values()
        .filter(|a| {
            subtree_ids.contains(&a.session_id)
                || a.detail
                    .get("root_session")
                    .and_then(|v| v.as_str())
                    .is_some_and(|r| r == session_id)
        })
        .cloned()
        .collect();

    let asks: Vec<PendingAsk> = s
        .session
        .asks
        .values()
        .filter(|a| subtree_ids.contains(&a.session_id))
        .cloned()
        .collect();

    let secrets: Vec<PendingSecret> = s
        .session
        .secrets
        .values()
        .filter(|sec| sec.session_id.is_empty() || subtree_ids.contains(&sec.session_id))
        .cloned()
        .collect();

    let forms: Vec<PendingElementForm> = s
        .session
        .forms
        .values()
        .filter(|f| subtree_ids.contains(&f.session_id))
        .cloned()
        .collect();

    let approval_refs: Vec<&PendingApproval> = approvals.iter().collect();
    let ask_refs: Vec<&PendingAsk> = asks.iter().collect();
    let secret_refs: Vec<&PendingSecret> = secrets.iter().collect();
    let form_refs: Vec<&PendingElementForm> = forms.iter().collect();

    let opts = BuildRowsOptions {
        session_id: Some(session_id),
        now_ms,
        child_names: Some(&child_names),
        collapse: true,
    };

    let slice = slice_mut(s, session_id);
    slice.rows = build_rows_with_options(
        &slice.entries,
        &approval_refs,
        &ask_refs,
        &secret_refs,
        &form_refs,
        &opts,
    );
    slice.rows_version = slice.rows_version.wrapping_add(1);
    if bump_prefix {
        slice.prefix_version = slice.prefix_version.wrapping_add(1);
    }
}

// ---------------------------------------------------------------------------
// Artifact hydration (`list_artifacts`)
// ---------------------------------------------------------------------------

fn fetch_session_artifacts(s: &mut State, session_id: &str) {
    let sid = session_id.to_owned();
    let sid_cb = sid.clone();
    s.rpc.call::<ListArtifacts>(
        (Some(sid), None, Some(200), None, None),
        move |s, res, _tx| {
            if let Ok(list) = res {
                if list.is_empty() {
                    return;
                }
                let mut map: BTreeMap<String, Artifact> = BTreeMap::new();
                for art in list {
                    map.insert(art.call_id.clone(), art);
                }
                {
                    let mut aux = STORE_AUX.lock().unwrap();
                    let meta = aux.meta.entry(sid_cb.clone()).or_default();
                    for (k, v) in &map {
                        meta.artifacts.insert(k.clone(), v.clone());
                    }
                }
                let mut changed = false;
                if let Some(slice) = s.session.slices.get_mut(&sid_cb) {
                    changed = attach_artifacts_to_entries(&mut slice.entries, &map);
                }
                if changed {
                    rebuild_rows(s, &sid_cb, false);
                }
            }
        },
    );
}

/// Attach a single live `Artifact` onto its matching tool entry (`ArtifactShown` event).
pub fn attach_artifact(s: &mut State, session_id: &str, call_id: &str, artifact: Artifact) {
    {
        let mut aux = STORE_AUX.lock().unwrap();
        let meta = aux.meta.entry(session_id.to_owned()).or_default();
        meta.artifacts.insert(call_id.to_owned(), artifact.clone());
    }
    let mut map = BTreeMap::new();
    map.insert(call_id.to_owned(), artifact);
    let mut changed = false;
    if let Some(slice) = s.session.slices.get_mut(session_id) {
        changed = attach_artifacts_to_entries(&mut slice.entries, &map);
    }
    if changed {
        rebuild_rows(s, session_id, false);
    }
}

fn attach_artifacts_to_entries(
    entries: &mut [Entry],
    artifacts: &BTreeMap<String, Artifact>,
) -> bool {
    if artifacts.is_empty() {
        return false;
    }
    let mut changed = false;
    for e in entries.iter_mut() {
        if let EntryKind::Tool { call_id, meta, .. } = &mut e.kind {
            if let Some(art) = artifacts.get(call_id) {
                if let Ok(val) = serde_json::to_value(art) {
                    if !meta.is_object() {
                        *meta = Value::Object(serde_json::Map::new());
                    }
                    if let Some(obj) = meta.as_object_mut() {
                        if obj.get("artifact") != Some(&val) {
                            obj.insert("artifact".to_owned(), val);
                            changed = true;
                        }
                    }
                }
            }
        }
    }
    changed
}

// ---------------------------------------------------------------------------
// Todos, Echo dedup, Next steps, Pinning / LRU, Meta accessors
// ---------------------------------------------------------------------------

/// Apply a monotonic `TodoSnapshot` to `slice.todos` (ignores older versions).
pub fn apply_todo_snapshot(slice: &mut SessionSlice, session_id: &str, snap: TodoSnapshot) -> bool {
    {
        let mut aux = STORE_AUX.lock().unwrap();
        let meta = aux.meta.entry(session_id.to_owned()).or_default();
        if snap.version < meta.todo_version {
            return false;
        }
        meta.todo_version = snap.version;
    }
    slice.todos = snap
        .items
        .into_iter()
        .enumerate()
        .map(|(idx, item)| {
            let status = match item.status {
                AgentStatus2::Pending => "pending",
                AgentStatus2::InProgress => "in_progress",
                AgentStatus2::Done => "done",
                AgentStatus2::Dropped => "dropped",
                AgentStatus2::Blocked => "blocked",
            };
            TodoItem {
                id: format!("todo-{idx}"),
                content: item.text,
                status: status.to_owned(),
                priority: item.reason,
            }
        })
        .collect();
    true
}

/// Record optimistically-sent user text so the engine's `TurnStarted` echo does not duplicate it.
pub fn mark_sent(session_id: &str, text: String) {
    let mut aux = STORE_AUX.lock().unwrap();
    let q = aux.sent.entry(session_id.to_owned()).or_default();
    q.push_back(text);
    if q.len() > 16 {
        q.pop_front();
    }
}

/// Consume a matching optimistic echo if present (`sessions.ts` `consumeSent`).
pub fn consume_sent(session_id: &str, text: &str) -> bool {
    let mut aux = STORE_AUX.lock().unwrap();
    let Some(q) = aux.sent.get_mut(session_id) else {
        return false;
    };
    if let Some(pos) = q.iter().position(|s| s == text) {
        q.remove(pos);
        return true;
    }
    false
}

/// Clear follow-up next-step suggestions (`NextSteps` strip).
pub fn dismiss_next_steps(s: &mut State, session_id: &str) {
    if let Some(slice) = s.session.slices.get_mut(session_id) {
        slice.next_steps.clear();
    }
}

/// Pin a session (e.g. while open in a pane) so LRU eviction never drops it.
pub fn pin_session(session_id: &str) {
    let mut aux = STORE_AUX.lock().unwrap();
    aux.pinned.insert(session_id.to_owned());
    aux.last_touched
        .insert(session_id.to_owned(), crate::composer_meta::money::now_ms());
}

pub fn unpin_session(session_id: &str) {
    let mut aux = STORE_AUX.lock().unwrap();
    aux.pinned.remove(session_id);
}

pub fn touch_session(session_id: &str) {
    let mut aux = STORE_AUX.lock().unwrap();
    aux.last_touched
        .insert(session_id.to_owned(), crate::composer_meta::money::now_ms());
}

/// Drop a deleted or evicted session cleanly from `State` and auxiliary stores.
pub fn unload_session(s: &mut State, session_id: &str) {
    s.session.slices.remove(session_id);
    {
        let mut aux = STORE_AUX.lock().unwrap();
        aux.meta.remove(session_id);
        aux.initial_inflight.remove(session_id);
        aux.older_inflight.remove(session_id);
        aux.sent.remove(session_id);
        aux.pinned.remove(session_id);
        aux.last_touched.remove(session_id);
    }
    crate::session::scroll::clear_session_scroll(session_id);
}

fn evict_lru_sessions(s: &mut State, keep_session_id: &str) {
    if s.session.slices.len() <= MAX_CACHED_SESSIONS {
        return;
    }
    let to_evict: Vec<String> = {
        let aux = STORE_AUX.lock().unwrap();
        let mut candidates: Vec<(String, u64)> = s
            .session
            .slices
            .iter()
            .filter(|(id, sl)| {
                id.as_str() != keep_session_id
                    && !sl.running
                    && !aux.pinned.contains(id.as_str())
            })
            .map(|(id, _)| {
                let ts = aux.last_touched.get(id).copied().unwrap_or(0);
                (id.clone(), ts)
            })
            .collect();
        candidates.sort_by_key(|(_, ts)| *ts);
        let excess = s.session.slices.len().saturating_sub(MAX_CACHED_SESSIONS);
        candidates
            .into_iter()
            .take(excess)
            .map(|(id, _)| id)
            .collect()
    };
    for id in to_evict {
        unload_session(s, &id);
    }
}

/// Read-only snapshot of auxiliary session metadata (effort, skills, queued steers, context editable, etc.).
pub fn session_meta(session_id: &str) -> SessionMeta {
    STORE_AUX
        .lock()
        .unwrap()
        .meta
        .get(session_id)
        .cloned()
        .unwrap_or_default()
}

/// Mutate auxiliary session metadata safely (used by `reduce.rs`).
pub fn with_meta_mut<F, R>(session_id: &str, f: F) -> R
where
    F: FnOnce(&mut SessionMeta) -> R,
{
    let mut aux = STORE_AUX.lock().unwrap();
    let meta = aux.meta.entry(session_id.to_owned()).or_default();
    f(meta)
}
