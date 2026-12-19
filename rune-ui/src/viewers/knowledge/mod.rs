//! Knowledge Explorer (`/knowledge`, `/knowledge/$`): directory tree sidebar, markdown document
//! viewer, YAML frontmatter, raw Markdown editor (`rune_kit::CodeEditor`), revision history diff
//! & restore sheet, backlinks/links rail, and debounced FTS search.
//!
//! Ports `crates/desktop/ui/src/components/knowledge/*` and `routes/knowledge*.tsx`.
//!
//! Owned by lane `viewer-knowledge`.

pub mod backlinks;
pub mod document;
pub mod editor;
pub mod explorer;
pub mod frontmatter;
pub mod history;
pub mod new_doc_dialog;
pub mod search_box;
pub mod status;
pub mod tree;

use std::collections::BTreeSet;
use std::time::Duration;

use rune::{Cx, El, Key, KeyEvent, TextEdit, Tx};

use crate::app::{Route, State};
use crate::bg::wake_keys;
use crate::composer::attach::{AttachKind, AttachRef};
use crate::library::router::{ViewHost, navigate_in_host};
use crate::status::{NoticeItem, NoticeKind};
use crate::wire;
use crate::wire::methods::{
    KnowledgeDelete, KnowledgeGet, KnowledgeHistory, KnowledgeList, KnowledgeReadRevision,
    KnowledgeRestore, KnowledgeRevision, KnowledgeSearch, KnowledgeSync as KnowledgeSyncMethod,
    KnowledgeWrite,
};
use crate::wire::types::{
    Change, Concept, HistoricalConcept, Hit, KnowledgeOp, KnowledgeSync, Meta, Revision,
};

/// Minimum query length before `knowledge_search` fires (`MIN = 3` in `SearchBox.tsx`).
pub const SEARCH_MIN_LEN: usize = 3;
/// Debounce delay in milliseconds for `SearchBox` (`200 ms` in `SearchBox.tsx`).
pub const SEARCH_DEBOUNCE_MS: u64 = 200;
/// History page size (`PAGE = 20` in `History.tsx`).
pub const HISTORY_PAGE_SIZE: u32 = 20;

/// Pending restore confirmation target inside the History sheet.
#[derive(Clone, Debug, PartialEq)]
pub struct RestoreTarget {
    pub id: String,
    pub commit: String,
    pub change: Change,
}

/// Top-level state for the Knowledge viewer stored at `State::viewers.knowledge`.
///
/// All frozen `pub` fields from the contract skeleton are preserved verbatim; additional
/// `pub(crate)` fields hold interactive editor, search-debounce, history-drill, and modal state.
pub struct KnowledgeState {
    // --- Frozen public fields ---
    pub list_loaded: bool,
    pub list_loading: bool,
    pub list_error: Option<String>,
    pub docs: Vec<Concept>,
    pub expanded_dirs: BTreeSet<String>,
    pub selected_path: Option<String>,
    pub current_doc: Option<Concept>,
    pub doc_loading: bool,
    pub editing: bool,
    pub editor_draft: String,
    pub dirty: bool,
    pub saving: bool,
    pub history_open: bool,
    pub history: Vec<Revision>,
    pub selected_revision: Option<String>,
    pub backlinks_open: bool,
    pub search_query: String,
    pub search_hits: Vec<Hit>,
    pub searching: bool,
    pub syncing: bool,
    pub new_dialog_open: bool,
    pub new_path_draft: String,
    pub new_title_draft: String,

    // --- Internal parity fields ---
    /// Directories explicitly collapsed by the user (since folders default open like `<Collapsible defaultOpen>`).
    pub(crate) collapsed_dirs: BTreeSet<String>,
    /// True once directory open state has been initialized from user interaction or RPC load.
    pub(crate) dirs_seeded: bool,
    /// `136 §8` Moon filter toggle: keep only entries touched by dreaming.
    pub(crate) dreaming_only: bool,
    /// Last completed `knowledge_sync` counts for the footer status bar.
    pub(crate) last_sync: Option<KnowledgeSync>,
    /// True once initial automatic `knowledge_sync` has been kicked off on mount.
    pub(crate) sync_started: bool,
    /// Error returned by the latest `knowledge_get`.
    pub(crate) doc_error: Option<String>,
    /// Monotonic request fence so late `knowledge_get` replies cannot overwrite a newer selection.
    pub(crate) doc_req_seq: u64,
    /// Active unsaved draft `(id, title)` created from `NewDocDialog` (`?draft=<title>` mode).
    pub(crate) draft_mode: Option<(String, String)>,
    /// Read-only historical snapshot mode `(id, change_commit, snapshot_commit)` (`49 §7`).
    pub(crate) historical_mode: Option<(String, String, String)>,
    pub(crate) historical_text: Option<HistoricalConcept>,
    pub(crate) historical_loading: bool,
    pub(crate) historical_error: Option<String>,
    pub(crate) historical_change: Option<Revision>,
    /// Live `TextEdit` driving `rune_kit::CodeEditor` in raw Markdown & draft modes.
    pub(crate) editor_edit: TextEdit,
    /// Original file content when the editor opened (used to compute `dirty`).
    pub(crate) editor_initial: String,
    /// Error from the latest `knowledge_write`.
    pub(crate) editor_error: Option<String>,
    /// Confirm-discard alert dialog open state when leaving a dirty editor.
    pub(crate) editor_confirm_discard: bool,
    /// Delete confirmation alert dialog open state.
    pub(crate) delete_confirm_open: bool,
    pub(crate) deleting: bool,
    /// Right-hand links/backlinks rail visibility (`railOpen` in `Document.tsx`, default `true`).
    pub(crate) rail_open: bool,
    /// Search input `TextEdit`.
    pub(crate) search_edit: TextEdit,
    /// Debounced trimmed search query currently displayed.
    pub(crate) search_debounced: String,
    /// Wall-clock deadline (in `poll` seconds) when the pending 200 ms debounce fires.
    pub(crate) search_due_at: Option<f64>,
    /// Set on input change so `poll` can compute `now + 0.200` on first tick if needed.
    pub(crate) search_pending_arm: bool,
    pub(crate) search_error: Option<String>,
    pub(crate) search_req_seq: u64,
    /// `NewDocDialog` inputs.
    pub(crate) new_path_edit: TextEdit,
    pub(crate) new_title_edit: TextEdit,
    /// History sheet scope (`None` = whole bundle; `Some(id)` = one concept).
    pub(crate) history_scope: Option<String>,
    /// Root scope the History sheet opened with (so drilling into a changed file shows a Back chevron).
    pub(crate) history_root_scope: Option<String>,
    pub(crate) history_limit: u32,
    pub(crate) history_has_more: bool,
    pub(crate) history_loading: bool,
    pub(crate) history_error: Option<String>,
    pub(crate) history_changes: Vec<Change>,
    pub(crate) history_req_seq: u64,
    pub(crate) revision_detail: Option<Revision>,
    pub(crate) revision_loading: bool,
    pub(crate) revision_error: Option<String>,
    pub(crate) revision_req_seq: u64,
    pub(crate) restoring: Option<RestoreTarget>,
    pub(crate) restore_pending: bool,
    pub(crate) restore_error: Option<String>,
    /// Most recent host context (`FullWindow` or `Tile`) so nested actions navigate in the right host.
    pub(crate) active_host: ViewHost,
    /// Flattened visible tree rows for `El::virtual_rows` (rebuilt off-thread on list load or on toggle).
    pub(crate) tree_rows: Vec<tree::FlatTreeRow>,
    /// Monotonic version counter for `tree_rows` (`0` = unbuilt; triggers inline fallback for direct fixtures).
    pub(crate) tree_rows_version: u64,
}

impl Default for KnowledgeState {
    fn default() -> Self {
        Self {
            list_loaded: false,
            list_loading: false,
            list_error: None,
            docs: Vec::new(),
            expanded_dirs: BTreeSet::new(),
            selected_path: None,
            current_doc: None,
            doc_loading: false,
            editing: false,
            editor_draft: String::new(),
            dirty: false,
            saving: false,
            history_open: false,
            history: Vec::new(),
            selected_revision: None,
            backlinks_open: true,
            search_query: String::new(),
            search_hits: Vec::new(),
            searching: false,
            syncing: false,
            new_dialog_open: false,
            new_path_draft: String::new(),
            new_title_draft: String::new(),
            collapsed_dirs: BTreeSet::new(),
            dirs_seeded: false,
            dreaming_only: false,
            last_sync: None,
            sync_started: false,
            doc_error: None,
            doc_req_seq: 0,
            draft_mode: None,
            historical_mode: None,
            historical_text: None,
            historical_loading: false,
            historical_error: None,
            historical_change: None,
            editor_edit: TextEdit::default(),
            editor_initial: String::new(),
            editor_error: None,
            editor_confirm_discard: false,
            delete_confirm_open: false,
            deleting: false,
            rail_open: true,
            search_edit: TextEdit::default(),
            search_debounced: String::new(),
            search_due_at: None,
            search_pending_arm: false,
            search_error: None,
            search_req_seq: 0,
            new_path_edit: TextEdit::default(),
            new_title_edit: TextEdit::default(),
            history_scope: None,
            history_root_scope: None,
            history_limit: HISTORY_PAGE_SIZE,
            history_has_more: false,
            history_loading: false,
            history_error: None,
            history_changes: Vec::new(),
            history_req_seq: 0,
            revision_detail: None,
            revision_loading: false,
            revision_error: None,
            revision_req_seq: 0,
            restoring: None,
            restore_pending: false,
            restore_error: None,
            active_host: ViewHost::FullWindow,
            tree_rows: Vec::new(),
            tree_rows_version: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Frozen lifecycle & entry points
// ---------------------------------------------------------------------------

pub fn start(_s: &mut State) {}

/// Ensure the Knowledge list, initial disk sync, and any requested concept path are loaded.
///
/// Handles deep paths like `architecture/sync.md` (normalizing optional leading `/` and `.md`)
/// and auto-expands every ancestor folder in `expanded_dirs`.
pub fn ensure_loaded(s: &mut State, path: Option<&str>) {
    if !s.viewers.knowledge.list_loaded && !s.viewers.knowledge.list_loading {
        fetch_list(s);
    }
    if !s.viewers.knowledge.sync_started {
        s.viewers.knowledge.sync_started = true;
        if std::env::var_os("THEUTH_OPEN_ROUTE").is_none() {
            run_sync(s, false);
        }
    }

    let normalized = path
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| normalize_concept_id(p, &s.viewers.knowledge.docs));

    match normalized {
        Some(id) => {
            expand_ancestors(&mut s.viewers.knowledge, &id);
            let same_selected = s.viewers.knowledge.selected_path.as_deref() == Some(id.as_str());
            let in_draft_for_id = s
                .viewers
                .knowledge
                .draft_mode
                .as_ref()
                .is_some_and(|(d_id, _)| d_id == &id);
            let in_hist_for_id = s
                .viewers
                .knowledge
                .historical_mode
                .as_ref()
                .is_some_and(|(h_id, _, _)| h_id == &id);

            if !same_selected {
                s.viewers.knowledge.selected_path = Some(id.clone());
                s.viewers.knowledge.editing = false;
                s.viewers.knowledge.editor_confirm_discard = false;
                s.viewers.knowledge.delete_confirm_open = false;
                if !in_draft_for_id {
                    s.viewers.knowledge.draft_mode = None;
                }
                if !in_hist_for_id {
                    s.viewers.knowledge.historical_mode = None;
                }
                s.viewers.knowledge.current_doc = None;
                s.viewers.knowledge.doc_error = None;
            }

            if !in_draft_for_id
                && !in_hist_for_id
                && s.viewers.knowledge.current_doc.as_ref().map(|c| c.meta.id.as_str())
                    != Some(id.as_str())
                && !s.viewers.knowledge.doc_loading
            {
                fetch_doc(s, &id);
            }
        }
        None => {
            s.viewers.knowledge.selected_path = None;
            s.viewers.knowledge.current_doc = None;
            s.viewers.knowledge.doc_error = None;
            s.viewers.knowledge.doc_loading = false;
            s.viewers.knowledge.draft_mode = None;
            s.viewers.knowledge.historical_mode = None;
            s.viewers.knowledge.editing = false;
            s.viewers.knowledge.editor_confirm_discard = false;
            s.viewers.knowledge.delete_confirm_open = false;
        }
    }
}

/// Live `Event::KnowledgeChanged` subscription handler: refreshes the tree list, active concept,
/// and open history sheet whenever the engine writes, deletes, or consolidates a concept.
pub fn on_event(s: &mut State, ev: &wire::Event, _tx: &mut Tx) {
    let wire::Event::KnowledgeChanged(kc) = ev else {
        return;
    };

    if s.viewers.knowledge.list_loaded || s.viewers.knowledge.selected_path.is_some() {
        fetch_list(s);
    }

    if let Some(active_id) = s.viewers.knowledge.selected_path.clone()
        && active_id == kc.id
        && s.viewers.knowledge.draft_mode.is_none()
        && s.viewers.knowledge.historical_mode.is_none()
    {
        if kc.op == KnowledgeOp::Delete {
            s.viewers.knowledge.current_doc = None;
            s.viewers.knowledge.doc_error = Some(format!("Document \"{}\" was deleted.", kc.id));
            s.viewers.knowledge.doc_loading = false;
        } else {
            fetch_doc(s, &active_id);
        }
    }

    if s.viewers.knowledge.history_open {
        let scope_matches = match s.viewers.knowledge.history_scope.as_deref() {
            None => true,
            Some(scope_id) => scope_id == kc.id,
        };
        if scope_matches {
            fetch_history(s);
        }
    }
}

/// Timer tick handler driving the 200 ms search debounce (`WakeKey::KNOWLEDGE_SEARCH`).
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let k = &mut s.viewers.knowledge;
    if k.search_pending_arm {
        k.search_pending_arm = false;
        let due = now + (SEARCH_DEBOUNCE_MS as f64 / 1000.0);
        k.search_due_at = Some(due);
        tx.wake_after_key(
            wake_keys::KNOWLEDGE_SEARCH,
            Duration::from_millis(SEARCH_DEBOUNCE_MS),
        );
        return false;
    }

    let Some(due) = k.search_due_at else {
        return false;
    };
    if now + 1e-4 < due {
        return false;
    }

    k.search_due_at = None;
    let trimmed = k.search_query.trim().to_owned();
    if trimmed == k.search_debounced && (trimmed.len() < SEARCH_MIN_LEN || k.searching) {
        return false;
    }
    k.search_debounced = trimmed.clone();

    if trimmed.len() >= SEARCH_MIN_LEN {
        run_search(s, trimmed);
    } else {
        s.viewers.knowledge.search_hits.clear();
        s.viewers.knowledge.search_error = None;
        s.viewers.knowledge.searching = false;
    }
    true
}

/// Global keyboard preview handler for Knowledge (`⌘S` saves raw/draft editor; `Escape` dismisses
/// confirmation dialogs, raw editor, history sheet, or new-doc dialog).
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let in_editor = s.viewers.knowledge.editing || s.viewers.knowledge.draft_mode.is_some();

    // `⌘S` / `Ctrl+S` writes while editing raw markdown or a new draft.
    if in_editor
        && !s.viewers.knowledge.editor_confirm_discard
        && matches!(k.key, Key::Command('s' | 'S'))
    {
        if !s.viewers.knowledge.saving {
            save_active_editor(s, tx);
        }
        return true;
    }

    if k.key == Key::Escape {
        if s.viewers.knowledge.editor_confirm_discard {
            s.viewers.knowledge.editor_confirm_discard = false;
            return true;
        }
        if s.viewers.knowledge.restoring.is_some() {
            close_restore_dialog(s);
            return true;
        }
        if s.viewers.knowledge.delete_confirm_open {
            s.viewers.knowledge.delete_confirm_open = false;
            return true;
        }
        if s.viewers.knowledge.new_dialog_open {
            s.viewers.knowledge.new_dialog_open = false;
            return true;
        }
        if in_editor {
            request_leave_editor(s, tx);
            return true;
        }
        if s.viewers.knowledge.history_open {
            s.viewers.knowledge.history_open = false;
            return true;
        }
    }

    false
}

/// Top-level route renderer called by `crate::library::router::view_route`.
pub fn view(s: &State, cx: &mut Cx<State>, path: Option<&str>, host: &ViewHost) -> El {
    explorer::view(s, cx, path, host)
}

// ---------------------------------------------------------------------------
// Path normalization & directory-tree helpers
// ---------------------------------------------------------------------------

/// Normalize a route splat (e.g. `"/architecture/sync.md"` -> `"architecture/sync"` unless a doc
/// literally uses `.md` in its id).
pub fn normalize_concept_id(raw: &str, docs: &[Concept]) -> String {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if docs.iter().any(|c| c.meta.id == trimmed) {
        return trimmed.to_owned();
    }
    if let Some(stripped) = trimmed.strip_suffix(".md") {
        return stripped.to_owned();
    }
    trimmed.to_owned()
}

/// Rebuild cached flattened rows for the virtualized directory tree.
pub(crate) fn rebuild_tree_rows(k: &mut KnowledgeState) {
    k.tree_rows = tree::flatten_tree(
        &k.docs,
        k.dreaming_only,
        &k.expanded_dirs,
        &k.collapsed_dirs,
        k.dirs_seeded,
    );
    k.tree_rows_version = k.tree_rows_version.wrapping_add(1).max(1);
}

/// Insert every ancestor directory segment of `id` (e.g. `"a"`, `"a/b"` for `"a/b/c"`) into
/// `expanded_dirs` and ensure none are marked collapsed.
pub fn expand_ancestors(k: &mut KnowledgeState, id: &str) {
    let segs: Vec<&str> = id.split('/').collect();
    if segs.len() <= 1 {
        return;
    }
    let mut changed = false;
    let mut acc = String::new();
    for seg in &segs[..segs.len() - 1] {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(seg);
        if k.expanded_dirs.insert(acc.clone()) {
            changed = true;
        }
        if k.collapsed_dirs.remove(&acc) {
            changed = true;
        }
    }
    if changed && k.tree_rows_version > 0 {
        rebuild_tree_rows(k);
    }
}

/// Collect all directory paths present in `docs`.
pub(crate) fn all_dir_paths(docs: &[Concept]) -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();
    for c in docs {
        let segs: Vec<&str> = c.meta.id.split('/').collect();
        if segs.len() > 1 {
            let mut acc = String::new();
            for seg in &segs[..segs.len() - 1] {
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(seg);
                dirs.insert(acc.clone());
            }
        }
    }
    dirs
}

/// Whether directory `dir_path` is currently expanded (`<Collapsible defaultOpen>` semantics,
/// while honoring explicit `expanded_dirs` fixtures and user toggles).
pub(crate) fn is_dir_expanded(k: &KnowledgeState, dir_path: &str) -> bool {
    if k.collapsed_dirs.contains(dir_path) {
        return false;
    }
    if k.expanded_dirs.contains(dir_path) {
        return true;
    }
    // Before any explicit seed/toggle (e.g. fresh scene fixture with empty `expanded_dirs`),
    // folders default open matching `Tree.tsx`.
    !k.dirs_seeded && k.expanded_dirs.is_empty()
}

/// Toggle a directory open/closed in `expanded_dirs` / `collapsed_dirs`.
pub(crate) fn toggle_dir(s: &mut State, dir_path: &str) {
    let k = &mut s.viewers.knowledge;
    if !k.dirs_seeded && k.expanded_dirs.is_empty() && k.collapsed_dirs.is_empty() {
        let all = all_dir_paths(&k.docs);
        k.expanded_dirs.extend(all);
        k.dirs_seeded = true;
    }
    if is_dir_expanded(k, dir_path) {
        k.expanded_dirs.remove(dir_path);
        k.collapsed_dirs.insert(dir_path.to_owned());
    } else {
        k.collapsed_dirs.remove(dir_path);
        k.expanded_dirs.insert(dir_path.to_owned());
    }
    rebuild_tree_rows(k);
}

/// Wrap a [`Meta`] entry from `KnowledgeList` into a lightweight [`Concept`] for `KnowledgeState::docs`.
fn meta_to_concept(meta: Meta) -> Concept {
    Concept {
        cited_by: Vec::new(),
        links: Vec::new(),
        meta,
        text: String::new(),
    }
}

// ---------------------------------------------------------------------------
// Toast / Notice helper
// ---------------------------------------------------------------------------

pub(crate) fn push_toast(s: &mut State, kind: NoticeKind, msg: impl Into<String>) {
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind,
            text: msg.into(),
            detail: None,
            created_ms: 0,
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
    );
}

// ---------------------------------------------------------------------------
// RPC Actions
// ---------------------------------------------------------------------------

fn query_supported(s: &State, methods: &[&str]) -> bool {
    let disc = s.rpc.discovery();
    if matches!(
        disc.phase,
        crate::rpc::DiscoveryPhase::Connecting | crate::rpc::DiscoveryPhase::Discovering
    ) && disc.document.is_none()
    {
        return true;
    }
    s.rpc.supports_query(methods)
}

/// Fetch all concept metadata via `methods::KnowledgeList` (decoded & flattened off-thread).
pub fn fetch_list(s: &mut State) {
    if !query_supported(s, &["knowledge_list"]) {
        return;
    }
    s.viewers.knowledge.list_loading = true;
    s.viewers.knowledge.list_error = None;
    let collapsed = s.viewers.knowledge.collapsed_dirs.clone();
    let mut expanded_seed = s.viewers.knowledge.expanded_dirs.clone();
    let dreaming_only = s.viewers.knowledge.dreaming_only;
    let selected_path = s.viewers.knowledge.selected_path.clone();

    s.rpc.call_map::<KnowledgeList, _>(
        (None, None, None, Some(100_000), None),
        move |metas| {
            let docs: Vec<Concept> = metas.into_iter().map(meta_to_concept).collect();
            let all_dirs = all_dir_paths(&docs);
            for d in all_dirs {
                if !collapsed.contains(&d) {
                    expanded_seed.insert(d);
                }
            }
            if let Some(ref sel) = selected_path {
                let segs: Vec<&str> = sel.split('/').collect();
                if segs.len() > 1 {
                    let mut acc = String::new();
                    for seg in &segs[..segs.len() - 1] {
                        if !acc.is_empty() {
                            acc.push('/');
                        }
                        acc.push_str(seg);
                        expanded_seed.insert(acc.clone());
                    }
                }
            }
            let flat_rows =
                tree::flatten_tree(&docs, dreaming_only, &expanded_seed, &collapsed, true);
            (docs, expanded_seed, flat_rows, dreaming_only)
        },
        move |st, res, _tx| {
            let k = &mut st.viewers.knowledge;
            k.list_loading = false;
            match res {
                Ok((docs, expanded, flat_rows, built_dreaming)) => {
                    k.list_loaded = true;
                    k.list_error = None;
                    k.docs = docs;
                    k.expanded_dirs.extend(expanded);
                    k.dirs_seeded = true;
                    if k.dreaming_only == built_dreaming {
                        k.tree_rows = flat_rows;
                        k.tree_rows_version = k.tree_rows_version.wrapping_add(1).max(1);
                    } else {
                        rebuild_tree_rows(k);
                    }
                    if let Some(sel) = k.selected_path.clone() {
                        expand_ancestors(k, &sel);
                    }
                }
                Err(e) => {
                    k.list_error = Some(e.message);
                }
            }
        },
    );
}

/// Fetch a single concept's full content, links, and backlinks via `methods::KnowledgeGet`.
pub fn fetch_doc(s: &mut State, id: &str) {
    if !query_supported(s, &["knowledge_get"]) {
        return;
    }
    let id_owned = id.to_owned();
    s.viewers.knowledge.doc_req_seq = s.viewers.knowledge.doc_req_seq.wrapping_add(1);
    let seq = s.viewers.knowledge.doc_req_seq;
    s.viewers.knowledge.doc_loading = true;
    s.viewers.knowledge.doc_error = None;
    s.rpc
        .call::<KnowledgeGet>((id_owned.clone(), None), move |st, res, _tx| {
            let k = &mut st.viewers.knowledge;
            if k.doc_req_seq != seq {
                return;
            }
            k.doc_loading = false;
            match res {
                Ok(concept) => {
                    k.doc_error = None;
                    // Also keep matching list entry's meta fresh.
                    if let Some(existing) = k.docs.iter_mut().find(|d| d.meta.id == concept.meta.id)
                    {
                        existing.meta = concept.meta.clone();
                        if k.tree_rows_version > 0 {
                            rebuild_tree_rows(k);
                        }
                    }
                    k.current_doc = Some(concept);
                }
                Err(e) => {
                    k.current_doc = None;
                    k.doc_error = Some(e.message);
                }
            }
        });
}

/// Sync the knowledge bundle from disk via `methods::KnowledgeSync`.
pub fn run_sync(s: &mut State, announce: bool) {
    if !query_supported(s, &["knowledge_sync"]) {
        return;
    }
    s.viewers.knowledge.syncing = true;
    s.rpc
        .call::<KnowledgeSyncMethod>((), move |st, res, _tx| {
            st.viewers.knowledge.syncing = false;
            match res {
                Ok(r) => {
                    st.viewers.knowledge.last_sync = Some(r.clone());
                    if announce {
                        push_toast(
                            st,
                            NoticeKind::Done,
                            format!(
                                "Synced: {} added, {} updated, {} removed",
                                r.added, r.updated, r.removed
                            ),
                        );
                    }
                }
                Err(e) => {
                    if announce {
                        push_toast(st, NoticeKind::Error, e.message);
                    }
                }
            }
            fetch_list(st);
        });
}

/// Run full-text search via `methods::KnowledgeSearch`.
pub fn run_search(s: &mut State, query: String) {
    if !s.rpc.supports_query(&["knowledge_search"]) {
        return;
    }
    s.viewers.knowledge.search_req_seq = s.viewers.knowledge.search_req_seq.wrapping_add(1);
    let seq = s.viewers.knowledge.search_req_seq;
    s.viewers.knowledge.searching = true;
    s.viewers.knowledge.search_error = None;
    s.rpc
        .call::<KnowledgeSearch>((query, Some(50), None), move |st, res, _tx| {
            let k = &mut st.viewers.knowledge;
            if k.search_req_seq != seq {
                return;
            }
            k.searching = false;
            match res {
                Ok(hits) => {
                    k.search_error = None;
                    k.search_hits = hits;
                }
                Err(e) => {
                    k.search_error = Some(e.message);
                }
            }
        });
}

/// Schedule debounced search after user edits `search_edit` (`200 ms`, `WakeKey::KNOWLEDGE_SEARCH`).
pub(crate) fn on_search_input_changed(s: &mut State, tx: &mut Tx) {
    let raw = s.viewers.knowledge.search_edit.text.clone();
    s.viewers.knowledge.search_query = raw.clone();
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        s.viewers.knowledge.search_debounced.clear();
        s.viewers.knowledge.search_hits.clear();
        s.viewers.knowledge.search_error = None;
        s.viewers.knowledge.searching = false;
        s.viewers.knowledge.search_due_at = None;
        s.viewers.knowledge.search_pending_arm = false;
        tx.cancel_wake(wake_keys::KNOWLEDGE_SEARCH);
        return;
    }
    s.viewers.knowledge.search_pending_arm = true;
    s.viewers.knowledge.search_due_at = None;
    tx.wake_after_key(wake_keys::KNOWLEDGE_SEARCH, Duration::from_millis(1));
}

/// Clear the search box immediately (e.g. `Escape` or clear button).
pub(crate) fn clear_search(s: &mut State, tx: &mut Tx) {
    s.viewers.knowledge.search_edit.replace_text("");
    s.viewers.knowledge.search_query.clear();
    s.viewers.knowledge.search_debounced.clear();
    s.viewers.knowledge.search_hits.clear();
    s.viewers.knowledge.search_error = None;
    s.viewers.knowledge.searching = false;
    s.viewers.knowledge.search_due_at = None;
    s.viewers.knowledge.search_pending_arm = false;
    tx.cancel_wake(wake_keys::KNOWLEDGE_SEARCH);
}

/// Open a concept document by id inside `host`.
pub fn open_doc(s: &mut State, id: &str, host: &ViewHost, tx: &mut Tx) {
    let clean = normalize_concept_id(id, &s.viewers.knowledge.docs);
    if clean.is_empty() {
        return;
    }
    s.viewers.knowledge.active_host = host.clone();
    s.viewers.knowledge.draft_mode = None;
    s.viewers.knowledge.historical_mode = None;
    s.viewers.knowledge.editing = false;
    s.viewers.knowledge.editor_confirm_discard = false;
    s.viewers.knowledge.delete_confirm_open = false;
    expand_ancestors(&mut s.viewers.knowledge, &clean);
    s.viewers.knowledge.selected_path = Some(clean.clone());
    s.viewers.knowledge.current_doc = None;
    s.viewers.knowledge.doc_error = None;
    let route = format!("/knowledge/{clean}");
    navigate_in_host(s, host, &route, tx);
    fetch_doc(s, &clean);
}

/// Navigate back to bare `/knowledge` (no active document).
pub fn clear_selection(s: &mut State, host: &ViewHost, tx: &mut Tx) {
    s.viewers.knowledge.active_host = host.clone();
    s.viewers.knowledge.selected_path = None;
    s.viewers.knowledge.current_doc = None;
    s.viewers.knowledge.doc_error = None;
    s.viewers.knowledge.doc_loading = false;
    s.viewers.knowledge.draft_mode = None;
    s.viewers.knowledge.historical_mode = None;
    s.viewers.knowledge.editing = false;
    s.viewers.knowledge.editor_confirm_discard = false;
    s.viewers.knowledge.delete_confirm_open = false;
    navigate_in_host(s, host, "/knowledge", tx);
}

/// Open `NewDocDialog` optionally prefilled with `(id, title)` (e.g. clicking a missing link).
pub fn open_new_dialog(s: &mut State, prefill_id: &str, prefill_title: &str, tx: &mut Tx) {
    let k = &mut s.viewers.knowledge;
    k.new_dialog_open = true;
    k.new_path_draft = prefill_id.to_owned();
    k.new_title_draft = prefill_title.to_owned();
    k.new_path_edit.replace_text(prefill_id);
    k.new_title_edit.replace_text(prefill_title);
    tx.focus_when_shown("knowledge/new-doc/id", true);
}

/// Enter unsaved draft editor mode (`?draft=<title>` in `Document.tsx` & `NewDocDialog.tsx`).
pub fn open_draft(s: &mut State, id: String, title: String, host: &ViewHost, tx: &mut Tx) {
    let initial = frontmatter::scaffold(&id, &title);
    let k = &mut s.viewers.knowledge;
    k.active_host = host.clone();
    k.new_dialog_open = false;
    k.selected_path = Some(id.clone());
    expand_ancestors(k, &id);
    k.draft_mode = Some((id.clone(), title));
    k.historical_mode = None;
    k.current_doc = None;
    k.doc_error = None;
    k.doc_loading = false;
    k.editing = false;
    k.editor_initial = initial.clone();
    k.editor_draft = initial.clone();
    k.editor_edit.replace_text(&initial);
    k.dirty = false;
    k.saving = false;
    k.editor_error = None;
    k.editor_confirm_discard = false;
    tx.focus_when_shown("knowledge/raw-editor", true);
}

/// Open the raw Markdown `CodeEditor` Sheet for an existing concept (`Open raw` in `Document.tsx`).
pub fn open_raw_editor(s: &mut State, initial_text: &str, tx: &mut Tx) {
    let k = &mut s.viewers.knowledge;
    k.editing = true;
    k.editor_initial = initial_text.to_owned();
    k.editor_draft = initial_text.to_owned();
    k.editor_edit.replace_text(initial_text);
    k.dirty = false;
    k.saving = false;
    k.editor_error = None;
    k.editor_confirm_discard = false;
    tx.focus_when_shown("knowledge/raw-editor", true);
}

/// Request leaving the active editor: prompts when dirty, otherwise closes immediately (`leave()` in `Editor.tsx`).
pub fn request_leave_editor(s: &mut State, tx: &mut Tx) {
    if s.viewers.knowledge.dirty {
        s.viewers.knowledge.editor_confirm_discard = true;
    } else {
        confirm_discard_editor(s, tx);
    }
}

/// Discard edits and close the active editor (returning to `/knowledge` if leaving a new draft).
pub fn confirm_discard_editor(s: &mut State, tx: &mut Tx) {
    let was_draft = s.viewers.knowledge.draft_mode.is_some();
    let host = s.viewers.knowledge.active_host.clone();
    let k = &mut s.viewers.knowledge;
    k.editor_confirm_discard = false;
    k.editing = false;
    k.dirty = false;
    k.editor_error = None;
    if was_draft {
        k.draft_mode = None;
        clear_selection(s, &host, tx);
    }
}

/// Write the active raw/draft editor buffer via `methods::KnowledgeWrite`.
pub fn save_active_editor(s: &mut State, _tx: &mut Tx) {
    let Some(id) = s
        .viewers
        .knowledge
        .draft_mode
        .as_ref()
        .map(|(id, _)| id.clone())
        .or_else(|| s.viewers.knowledge.selected_path.clone())
    else {
        return;
    };
    let text = s.viewers.knowledge.editor_edit.text.clone();
    s.viewers.knowledge.editor_draft = text.clone();
    s.viewers.knowledge.saving = true;
    s.viewers.knowledge.editor_error = None;

    let id_for_cb = id.clone();
    s.rpc
        .call::<KnowledgeWrite>((id, text), move |st, res, tx| {
            st.viewers.knowledge.saving = false;
            match res {
                Ok(_meta) => {
                    let was_draft = st.viewers.knowledge.draft_mode.take().is_some();
                    st.viewers.knowledge.editing = false;
                    st.viewers.knowledge.dirty = false;
                    st.viewers.knowledge.editor_error = None;
                    st.viewers.knowledge.editor_confirm_discard = false;
                    push_toast(st, NoticeKind::Done, "Saved");
                    fetch_list(st);
                    if was_draft {
                        let host = st.viewers.knowledge.active_host.clone();
                        open_doc(st, &id_for_cb, &host, tx);
                    } else {
                        fetch_doc(st, &id_for_cb);
                    }
                }
                Err(e) => {
                    st.viewers.knowledge.editor_error = Some(e.message);
                }
            }
        });
}

/// Delete the active concept via `methods::KnowledgeDelete`.
pub fn delete_active_doc(s: &mut State, _tx: &mut Tx) {
    let Some(id) = s.viewers.knowledge.selected_path.clone() else {
        return;
    };
    s.viewers.knowledge.deleting = true;
    let id_cb = id.clone();
    s.rpc
        .call::<KnowledgeDelete>((id,), move |st, res, tx| {
            st.viewers.knowledge.deleting = false;
            st.viewers.knowledge.delete_confirm_open = false;
            match res {
                Ok(()) => {
                    push_toast(st, NoticeKind::Done, format!("Deleted {id_cb}"));
                    fetch_list(st);
                    let host = st.viewers.knowledge.active_host.clone();
                    clear_selection(st, &host, tx);
                }
                Err(e) => {
                    push_toast(st, NoticeKind::Error, e.message);
                }
            }
        });
}

/// Open the History slide-over sheet scoped to `scope` (`None` = whole bundle) and optional `initial_commit`.
pub fn open_history_sheet(s: &mut State, scope: Option<String>, initial_commit: Option<String>) {
    let k = &mut s.viewers.knowledge;
    k.history_open = true;
    k.history_root_scope = scope.clone();
    k.history_scope = scope;
    k.history_limit = HISTORY_PAGE_SIZE;
    k.history_has_more = false;
    k.history_changes.clear();
    k.history.clear();
    k.history_error = None;
    k.selected_revision = initial_commit.clone();
    k.revision_detail = None;
    k.revision_error = None;
    k.restoring = None;
    k.restore_error = None;
    k.restore_pending = false;
    fetch_history(s);
    if let Some(commit) = initial_commit {
        let sc = s.viewers.knowledge.history_scope.clone();
        fetch_revision(s, commit, sc);
    }
}

/// Drill into a changed concept's history inside the open History sheet (or return to root scope).
pub(crate) fn set_history_scope(s: &mut State, next_scope: Option<String>) {
    let k = &mut s.viewers.knowledge;
    k.history_scope = next_scope;
    k.history_limit = HISTORY_PAGE_SIZE;
    k.history_has_more = false;
    k.history_changes.clear();
    k.history.clear();
    k.history_error = None;
    k.selected_revision = None;
    k.revision_detail = None;
    k.revision_error = None;
    k.restoring = None;
    k.restore_error = None;
    fetch_history(s);
}

/// Fetch commit list for the active History sheet scope via `methods::KnowledgeHistory`.
pub fn fetch_history(s: &mut State) {
    if !s.rpc.supports_query(&["knowledge_history"]) {
        return;
    }
    let scope = s.viewers.knowledge.history_scope.clone();
    let limit = s.viewers.knowledge.history_limit;
    s.viewers.knowledge.history_req_seq = s.viewers.knowledge.history_req_seq.wrapping_add(1);
    let seq = s.viewers.knowledge.history_req_seq;
    s.viewers.knowledge.history_loading = true;
    s.viewers.knowledge.history_error = None;

    // Request `limit + 1` to detect whether an older page exists (exact `History.tsx` technique).
    s.rpc
        .call::<KnowledgeHistory>((scope.clone(), Some(limit + 1)), move |st, res, _tx| {
            let k = &mut st.viewers.knowledge;
            if k.history_req_seq != seq {
                return;
            }
            k.history_loading = false;
            match res {
                Ok(hist) => {
                    k.history_error = None;
                    let limit_usize = limit as usize;
                    k.history_has_more = hist.changes.len() > limit_usize;
                    let mut changes = hist.changes;
                    if changes.len() > limit_usize {
                        changes.truncate(limit_usize);
                    }
                    k.history = changes
                        .iter()
                        .cloned()
                        .map(|change| Revision {
                            change,
                            files: Vec::new(),
                            parent: None,
                        })
                        .collect();
                    k.history_changes = changes;

                    let current = k
                        .selected_revision
                        .clone()
                        .or_else(|| k.history_changes.first().map(|c| c.commit.clone()));
                    if let Some(commit) = current {
                        let already_loaded = k
                            .revision_detail
                            .as_ref()
                            .is_some_and(|r| same_commit(&r.change.commit, &commit));
                        k.selected_revision = Some(commit.clone());
                        if !already_loaded {
                            fetch_revision(st, commit, scope);
                        }
                    }
                }
                Err(e) => {
                    k.history_error = Some(e.message);
                }
            }
        });
}

/// Fetch one commit's unified diffs via `methods::KnowledgeRevision`.
pub fn fetch_revision(s: &mut State, commit: String, scope: Option<String>) {
    if !s.rpc.supports_query(&["knowledge_revision"]) {
        return;
    }
    s.viewers.knowledge.revision_req_seq = s.viewers.knowledge.revision_req_seq.wrapping_add(1);
    let seq = s.viewers.knowledge.revision_req_seq;
    s.viewers.knowledge.revision_loading = true;
    s.viewers.knowledge.revision_error = None;
    s.rpc
        .call::<KnowledgeRevision>((commit, scope), move |st, res, _tx| {
            let k = &mut st.viewers.knowledge;
            if k.revision_req_seq != seq {
                return;
            }
            k.revision_loading = false;
            match res {
                Ok(rev) => {
                    k.revision_error = None;
                    // Also hydrate matching entry in `k.history` for consistency.
                    if let Some(slot) = k
                        .history
                        .iter_mut()
                        .find(|r| same_commit(&r.change.commit, &rev.change.commit))
                    {
                        *slot = rev.clone();
                    }
                    k.revision_detail = Some(rev);
                }
                Err(e) => {
                    k.revision_error = Some(e.message);
                }
            }
        });
}

/// Open a read-only historical snapshot (`?change=<c>&snapshot=<s>` mode from `Document.tsx`).
pub fn open_historical_snapshot(s: &mut State, id: String, change: String, snapshot: String) {
    let k = &mut s.viewers.knowledge;
    k.selected_path = Some(id.clone());
    k.draft_mode = None;
    k.editing = false;
    k.historical_mode = Some((id.clone(), change.clone(), snapshot.clone()));
    k.historical_text = None;
    k.historical_change = None;
    k.historical_loading = true;
    k.historical_error = None;

    if s.rpc.supports_query(&["knowledge_read_revision"]) {
        let id_c = id.clone();
        s.rpc
            .call::<KnowledgeReadRevision>((id_c, snapshot), |st, res, _tx| {
                st.viewers.knowledge.historical_loading = false;
                match res {
                    Ok(hc) => {
                        st.viewers.knowledge.historical_error = None;
                        st.viewers.knowledge.historical_text = Some(hc);
                    }
                    Err(e) => {
                        st.viewers.knowledge.historical_error = Some(e.message);
                    }
                }
            });
    }
    if s.rpc.supports_query(&["knowledge_revision"]) {
        s.rpc
            .call::<KnowledgeRevision>((change, Some(id)), |st, res, _tx| {
                if let Ok(rev) = res {
                    st.viewers.knowledge.historical_change = Some(rev);
                }
            });
    }
}

/// Restore a concept file from a historical commit via `methods::KnowledgeRestore`.
pub fn execute_restore(s: &mut State, id: String, commit: String) {
    s.viewers.knowledge.restore_pending = true;
    s.viewers.knowledge.restore_error = None;
    let id_cb = id.clone();
    s.rpc
        .call::<KnowledgeRestore>((id, Some(commit)), move |st, res, _tx| {
            st.viewers.knowledge.restore_pending = false;
            match res {
                Ok(change) => {
                    st.viewers.knowledge.restoring = None;
                    st.viewers.knowledge.restore_error = None;
                    push_toast(
                        st,
                        NoticeKind::Done,
                        format!("Restored {id_cb} from {}", change.commit),
                    );
                    fetch_list(st);
                    if st.viewers.knowledge.selected_path.as_deref() == Some(id_cb.as_str()) {
                        fetch_doc(st, &id_cb);
                    }
                    if st.viewers.knowledge.history_open {
                        fetch_history(st);
                    }
                }
                Err(e) => {
                    st.viewers.knowledge.restore_error = Some(e.message);
                }
            }
        });
}

pub(crate) fn close_restore_dialog(s: &mut State) {
    s.viewers.knowledge.restoring = None;
    s.viewers.knowledge.restore_error = None;
    s.viewers.knowledge.restore_pending = false;
}

/// Whether two commit ids refer to the same commit (prefix match handles 7-char vs full SHA).
pub(crate) fn same_commit(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}

/// "Ask theuth…" (`Document.tsx:103`): attaches this concept to the composer and opens New Chat.
pub(crate) fn ask_theuth_about(s: &mut State, meta: &Meta, tx: &mut Tx) {
    let title = if meta.title.trim().is_empty() {
        meta.id.clone()
    } else {
        meta.title.clone()
    };
    let ref_item = AttachRef {
        kind: AttachKind::Knowledge,
        id: meta.id.clone(),
        title,
        meta: meta.r#type.clone(),
    };
    s.attach.add_ref(ref_item);
    crate::app::navigate(s, Route::NewChat, tx);
}

/// "Attach to chat…" (`Document.tsx:402`): attaches this concept to the active composer.
pub(crate) fn attach_to_chat(s: &mut State, meta: &Meta) {
    let title = if meta.title.trim().is_empty() {
        meta.id.clone()
    } else {
        meta.title.clone()
    };
    let ref_item = AttachRef {
        kind: AttachKind::Knowledge,
        id: meta.id.clone(),
        title: title.clone(),
        meta: meta.r#type.clone(),
    };
    s.attach.add_ref(ref_item);
    push_toast(s, NoticeKind::Info, format!("Attached \"{title}\" to composer"));
}

// ---------------------------------------------------------------------------
// Internal Markdown link resolution (ports `lib/resolveLink.ts` verbatim)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    External,
    Anchor,
    Absolute,
    Relative,
    Other,
}

/// Classify a raw link target (`classify` in `lib/resolveLink.ts`).
pub fn classify_link(href: &str) -> LinkKind {
    let t = href.trim();
    if t.is_empty() {
        return LinkKind::Other;
    }
    if t.starts_with('#') {
        return LinkKind::Anchor;
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("//")
        || lower.contains("://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("data:")
    {
        return LinkKind::External;
    }
    if t.starts_with('/') {
        LinkKind::Absolute
    } else {
        LinkKind::Relative
    }
}

/// Resolve an internal markdown or wiki link relative to `source_id` (`resolveLink` in `lib/resolveLink.ts`).
pub fn resolve_link(source_id: &str, href: &str) -> Option<String> {
    let kind = classify_link(href);
    if !matches!(kind, LinkKind::Absolute | LinkKind::Relative) {
        return None;
    }
    let raw = href.trim();
    let t = match raw.find('#') {
        Some(idx) => &raw[..idx],
        None => raw,
    };
    if t.is_empty() || t.ends_with('/') {
        return None;
    }
    let mut segs: Vec<String> = match kind {
        LinkKind::Absolute => Vec::new(),
        LinkKind::Relative => {
            let parts: Vec<&str> = source_id.split('/').collect();
            if parts.len() > 1 {
                parts[..parts.len() - 1]
                    .iter()
                    .map(|p| (*p).to_owned())
                    .collect()
            } else {
                Vec::new()
            }
        }
        _ => return None,
    };
    for comp in t.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." {
            segs.pop();
        } else {
            segs.push(comp.to_owned());
        }
    }
    let last = segs.last_mut()?;
    if let Some(stripped) = last.strip_suffix(".md") {
        *last = stripped.to_owned();
    }
    if segs.iter().all(|s| frontmatter::is_valid_segment(s)) {
        Some(segs.join("/"))
    } else {
        None
    }
}
