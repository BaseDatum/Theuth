//! Pure session tree, remote-root mirror folding, machine placement, and row-bucketing algorithms.
//!
//! Ports `lib/session-tree.ts`, `lib/remote-roots.ts`, `lib/session-location.ts`,
//! `lib/remote-model.ts`, and `SessionList.tsx` row bucketing / lens filtering.
//! Owned by the `sidebar-store` lane.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::new_chat::pickers::{Lens, MAIN_ID};
use crate::sidebar::store::{LiveActivity, PendingCounts};
use crate::wire::types::{MeshStatus, ObservedState, Project, SessionKind, SessionSummary};

const DAY_MS: i64 = 86_400_000;

/// One flattened virtualized row in `SessionList`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Header {
        key: String,
        label: String,
    },
    Project {
        key: String,
        name: Option<String>,
        count: usize,
        running: usize,
        collapsed: bool,
    },
    Session {
        key: String,
        id: String,
        in_active: bool,
        lingering: bool,
    },
    AgentTree {
        key: String,
        root_id: String,
    },
    ArchivedToggle {
        key: String,
        count: usize,
        open: bool,
    },
}

/// Precomputed `O(N)` lookup index over a `SessionSummary` slice (`CONTRACT.md § P.3.3`).
///
/// Built once off-thread when `ListSessions` arrives (via `Rpc::call_map`) and refreshed on
/// structural `sessions` mutations, turning every `get`, `root_of`, `open_target`, `is_root_chat`,
/// and `subtree` lookup from `O(N log N)` into `O(1)`.
#[derive(Clone, Debug, Default)]
pub struct SessionIndex {
    session_count: usize,
    by_id: HashMap<String, usize>,
    root_of: HashMap<String, String>,
    open_target: HashMap<String, String>,
    mirrored_root_to_proxy: HashMap<String, String>,
    root_chats: HashSet<String>,
    subtrees: HashMap<String, Vec<String>>,
    children_by_parent: HashMap<String, Vec<String>>,
}

impl SessionIndex {
    /// Build all mirror/root/open_target/subtree maps in a single `O(N)` pass over `sessions`.
    pub fn build(sessions: &[SessionSummary]) -> Self {
        let n = sessions.len();
        let mut by_id: HashMap<String, usize> = HashMap::with_capacity(n);
        for (idx, s) in sessions.iter().enumerate() {
            by_id.insert(s.id.clone(), idx);
        }

        let mut mirrored_root_to_proxy: HashMap<String, String> = HashMap::new();
        let mut open_target: HashMap<String, String> = HashMap::new();
        for s in sessions {
            if s.parent.is_none() {
                continue;
            }
            let Some(remote_id) = s.remote_session.as_deref() else {
                continue;
            };
            if remote_id == s.id.as_str() {
                continue;
            }
            let Some(&remote_idx) = by_id.get(remote_id) else {
                continue;
            };
            let remote_root = &sessions[remote_idx];
            if remote_root.parent.is_some()
                || mirrored_root_to_proxy.contains_key(remote_root.id.as_str())
            {
                continue;
            }
            mirrored_root_to_proxy.insert(remote_root.id.clone(), s.id.clone());
            open_target.insert(s.id.clone(), remote_root.id.clone());
        }

        let mut root_chats: HashSet<String> = HashSet::with_capacity(n);
        for s in sessions {
            if s.parent.is_none()
                && s.desk.is_none()
                && is_chat_kind(s.kind)
                && not_study(s)
                && !mirrored_root_to_proxy.contains_key(s.id.as_str())
            {
                root_chats.insert(s.id.clone());
            }
        }

        // Resolve each session's root chat id in amortized O(N) with path compression for acyclic
        // chains while preserving exact cycle-termination semantics.
        let mut root_of: HashMap<String, String> = HashMap::new();
        let mut path: Vec<&str> = Vec::new();
        for s in sessions {
            let start = s.id.as_str();
            if root_of.contains_key(start) {
                continue;
            }
            let first_next = s
                .parent
                .as_deref()
                .or_else(|| mirrored_root_to_proxy.get(start).map(String::as_str));
            let Some(mut cur) = first_next else {
                continue;
            };
            path.clear();
            path.push(start);
            let mut hit_cycle = false;
            let resolved: String = loop {
                if let Some(cached) = root_of.get(cur) {
                    break cached.clone();
                }
                if path.contains(&cur) {
                    hit_cycle = true;
                    break cur.to_owned();
                }
                path.push(cur);
                let next = by_id
                    .get(cur)
                    .and_then(|&idx| sessions[idx].parent.as_deref())
                    .or_else(|| mirrored_root_to_proxy.get(cur).map(String::as_str));
                match next {
                    Some(parent_id) => cur = parent_id,
                    None => break cur.to_owned(),
                }
            };
            if hit_cycle {
                if resolved.as_str() != start {
                    root_of.insert(start.to_owned(), resolved);
                }
            } else {
                for &node in &path {
                    if node != resolved.as_str() {
                        root_of.insert(node.to_owned(), resolved.clone());
                    }
                }
            }
        }

        let mut subtrees: HashMap<String, Vec<String>> = HashMap::new();
        let mut children_by_parent: HashMap<String, Vec<String>> = HashMap::new();
        for s in sessions {
            if let Some(parent_id) = s.parent.as_deref() {
                children_by_parent
                    .entry(parent_id.to_owned())
                    .or_default()
                    .push(s.id.clone());
            }
            if s.parent.is_none() || !not_advisor(s) || (s.archived && !is_stream(s)) {
                continue;
            }
            let root = root_of
                .get(s.id.as_str())
                .map_or(s.id.as_str(), String::as_str);
            if root == s.id.as_str() {
                continue;
            }
            subtrees
                .entry(root.to_owned())
                .or_default()
                .push(s.id.clone());
        }

        Self {
            session_count: n,
            by_id,
            root_of,
            open_target,
            mirrored_root_to_proxy,
            root_chats,
            subtrees,
            children_by_parent,
        }
    }

    /// Number of sessions indexed when [`SessionIndex::build`] ran.
    pub fn len(&self) -> usize {
        self.session_count
    }

    /// True when zero sessions were indexed.
    pub fn is_empty(&self) -> bool {
        self.session_count == 0
    }

    /// `O(1)` lookup by session id.
    pub fn get<'a>(&self, id: &str, sessions: &'a [SessionSummary]) -> Option<&'a SessionSummary> {
        let &idx = self.by_id.get(id)?;
        sessions.get(idx).filter(|s| s.id.as_str() == id)
    }

    /// `O(1)` root chat id (falls back to `id` if unknown).
    pub fn root_of<'a>(&'a self, id: &'a str) -> &'a str {
        self.root_of.get(id).map_or(id, String::as_str)
    }

    /// `O(1)` navigation target (folds mirrored remote root onto its proxy).
    pub fn open_target<'a>(&'a self, id: &'a str) -> &'a str {
        self.open_target.get(id).map_or(id, String::as_str)
    }

    /// `O(1)` root chat predicate (matches [`is_root_chat`]).
    pub fn is_root_chat(&self, id: &str) -> bool {
        self.root_chats.contains(id)
    }

    /// `O(1)` slice of session ids in `root_id`'s subtree (empty slice if none).
    pub fn subtree(&self, root_id: &str) -> &[String] {
        self.subtrees.get(root_id).map_or(&[], Vec::as_slice)
    }

    /// `O(subtree)` BFS of every descendant session id under `root_id` (including archived
    /// children and works when `root_id` is itself a subagent).
    pub fn all_descendants<'a>(&'a self, root_id: &'a str) -> Vec<&'a str> {
        let Some(first) = self.children_by_parent.get(root_id) else {
            return Vec::new();
        };
        let mut seen: HashSet<&'a str> = HashSet::new();
        seen.insert(root_id);
        let mut out: Vec<&'a str> = Vec::with_capacity(first.len());
        let mut idx = 0usize;
        for child in first {
            if seen.insert(child.as_str()) {
                out.push(child.as_str());
            }
        }
        while idx < out.len() {
            let cur = out[idx];
            idx += 1;
            if let Some(children) = self.children_by_parent.get(cur) {
                for child in children {
                    if seen.insert(child.as_str()) {
                        out.push(child.as_str());
                    }
                }
            }
        }
        out
    }

    /// `O(1)` membership test for `id` in the indexed session slice.
    pub(crate) fn contains_id(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }

    /// `O(1)` slice index for `id` in the indexed `sessions` vector.
    pub(crate) fn index_of(&self, id: &str) -> Option<usize> {
        self.by_id.get(id).copied()
    }

    /// `O(1)` lookup of the proxy session standing in for a mirrored `remote_root_id`.
    pub(crate) fn proxy_for_remote_root<'a>(&'a self, remote_root_id: &str) -> Option<&'a str> {
        self.mirrored_root_to_proxy
            .get(remote_root_id)
            .map(String::as_str)
    }

    /// `O(1)` lookup of the mirrored remote root id claimed by `proxy_id`.
    pub(crate) fn mirrored_remote_of<'a>(&'a self, proxy_id: &str) -> Option<&'a str> {
        self.open_target.get(proxy_id).map(String::as_str)
    }
}

/// Resolved remote-root mirror pairing (`lib/remote-roots.ts`) used by legacy unindexed helpers.
///
/// When a subagent proxy (`parent.is_some()` with `remote_session = Some(r_id)`) points at a
/// replicated root row `r` (`r.parent.is_none()`), `r` is folded under the proxy rather than
/// shown as a duplicate top-level chat.
struct RemoteMirrors<'a> {
    by_id: HashMap<&'a str, &'a SessionSummary>,
    /// Mirrored remote root id -> first proxy claiming it.
    roots: HashMap<&'a str, &'a SessionSummary>,
    /// Proxy id -> its mirrored remote root.
    proxies: HashMap<&'a str, &'a SessionSummary>,
}

fn remote_mirrors<'a>(sessions: &'a [SessionSummary]) -> RemoteMirrors<'a> {
    let mut by_id: HashMap<&'a str, &'a SessionSummary> = HashMap::with_capacity(sessions.len());
    for s in sessions {
        by_id.insert(s.id.as_str(), s);
    }

    let mut roots: HashMap<&'a str, &'a SessionSummary> = HashMap::new();
    let mut proxies: HashMap<&'a str, &'a SessionSummary> = HashMap::new();

    for s in sessions {
        if s.parent.is_none() {
            continue;
        }
        let Some(remote_id) = s.remote_session.as_deref() else {
            continue;
        };
        if remote_id == s.id.as_str() {
            continue;
        }
        let Some(&remote_root) = by_id.get(remote_id) else {
            continue;
        };
        if remote_root.parent.is_some() || roots.contains_key(remote_root.id.as_str()) {
            continue;
        }
        roots.insert(remote_root.id.as_str(), s);
        proxies.insert(s.id.as_str(), remote_root);
    }

    RemoteMirrors {
        by_id,
        roots,
        proxies,
    }
}

/// Exclude hidden advisor and headless system rows (`notAdvisor` in `lib/session-tree.ts`).
fn not_advisor(s: &SessionSummary) -> bool {
    !matches!(s.kind, SessionKind::Advisor | SessionKind::System)
}

/// Exclude autoresearch study schedule sessions (`notStudy` in `lib/session-tree.ts`).
fn not_study(s: &SessionSummary) -> bool {
    !s.title.starts_with("autoresearch-")
}

/// True for parallel desk streams (`isStream` in `lib/session-tree.ts`).
fn is_stream(s: &SessionSummary) -> bool {
    s.kind == SessionKind::Stream
}

/// True for chat-like root session kinds (`Chat` and `Ask`).
fn is_chat_kind(kind: SessionKind) -> bool {
    matches!(kind, SessionKind::Chat | SessionKind::Ask)
}

fn root_of_with_mirrors<'a>(id: &'a str, mirrors: &RemoteMirrors<'a>) -> &'a str {
    let mut cur = id;
    let mut visited: HashSet<&'a str> = HashSet::new();
    while visited.insert(cur) {
        let next = mirrors
            .by_id
            .get(cur)
            .and_then(|s| s.parent.as_deref())
            .or_else(|| mirrors.roots.get(cur).map(|p| p.id.as_str()));
        match next {
            Some(parent_id) => cur = parent_id,
            None => break,
        }
    }
    cur
}

fn pending_has_work(p: &PendingCounts) -> bool {
    p.jobs > 0 || p.ptys > 0 || p.reminders > 0 || p.approvals > 0 || p.asks > 0
}

fn in_lens(lens: &Lens, project: Option<&str>) -> bool {
    if lens.id == MAIN_ID {
        return true;
    }
    let Some(allowed) = lens.projects.as_deref() else {
        return true;
    };
    let Some(proj) = project else {
        return false;
    };
    allowed.iter().any(|p| p.as_str() == proj)
}

/// True when `sess` is a top-level chat (no parent, not a desk, not a mirrored remote root).
pub fn is_root_chat(sess: &SessionSummary, sessions: &[SessionSummary]) -> bool {
    if sess.parent.is_some()
        || sess.desk.is_some()
        || !is_chat_kind(sess.kind)
        || !not_study(sess)
    {
        return false;
    }
    !sessions.iter().any(|p| {
        p.parent.is_some()
            && p.remote_session.as_deref() == Some(sess.id.as_str())
            && p.id.as_str() != sess.id.as_str()
    })
}

/// Session id to open when clicking `id` (resolves proxy rows to their mirrored remote root).
pub fn open_target<'a>(id: &'a str, sessions: &'a [SessionSummary]) -> &'a str {
    let mirrors = remote_mirrors(sessions);
    mirrors.proxies.get(id).map_or(id, |r| r.id.as_str())
}

/// Walk parent links (including mirrored proxies) to find the root chat id of `id`.
pub fn root_of<'a>(id: &'a str, sessions: &'a [SessionSummary]) -> &'a str {
    let mirrors = remote_mirrors(sessions);
    root_of_with_mirrors(id, &mirrors)
}

/// Map each root session id to its non-advisor, non-archived descendant session ids.
pub fn subtrees(sessions: &[SessionSummary]) -> BTreeMap<String, Vec<String>> {
    SessionIndex::build(sessions)
        .subtrees
        .into_iter()
        .collect()
}

/// Whether `sess` itself is actively running or holding live work.
pub fn is_session_running(
    sess: &SessionSummary,
    activities: &BTreeMap<String, LiveActivity>,
    pending: &BTreeMap<String, PendingCounts>,
) -> bool {
    if let Some(obs) = sess.observed.as_ref() {
        return matches!(obs.state, ObservedState::Running | ObservedState::RequiresAction);
    }
    if sess.running {
        return true;
    }
    if activities
        .get(&sess.id)
        .is_some_and(|act| *act != LiveActivity::Idle)
    {
        return true;
    }
    pending.get(&sess.id).is_some_and(pending_has_work)
}

/// Root session ids that are currently active (running, waiting, or with live jobs/PTYs/reminders/children)
/// using a precomputed [`SessionIndex`] in `O(N)` time (`CONTRACT.md § P.3.3`).
pub fn active_roots_with_index(
    sessions: &[SessionSummary],
    index: &SessionIndex,
    activities: &BTreeMap<String, LiveActivity>,
    pending: &BTreeMap<String, PendingCounts>,
) -> BTreeSet<String> {
    let mut active = BTreeSet::new();

    for s in sessions {
        if !index.is_root_chat(&s.id) {
            continue;
        }
        let self_active = is_session_running(s, activities, pending);
        let child_active = !self_active
            && index.subtree(&s.id).iter().any(|child_id| {
                let direct = index
                    .get(child_id, sessions)
                    .is_some_and(|child| is_session_running(child, activities, pending));
                let mirrored = !direct
                    && index
                        .mirrored_remote_of(child_id)
                        .and_then(|remote_id| index.get(remote_id, sessions))
                        .is_some_and(|remote| is_session_running(remote, activities, pending));
                direct || mirrored
            });
        if self_active || child_active {
            active.insert(s.id.clone());
        }
    }

    active
}

/// Root session ids that are currently active (running, waiting, or with live jobs/PTYs/reminders/children).
pub fn active_roots(
    sessions: &[SessionSummary],
    activities: &BTreeMap<String, LiveActivity>,
    pending: &BTreeMap<String, PendingCounts>,
) -> BTreeSet<String> {
    let index = SessionIndex::build(sessions);
    active_roots_with_index(sessions, &index, activities, pending)
}

/// Count of non-archived finished subagents under `root_id` eligible for `archive_finished_subagents`.
pub fn finished_subagent_count(
    root_id: &str,
    sessions: &[SessionSummary],
    activities: &BTreeMap<String, LiveActivity>,
    pending: &BTreeMap<String, PendingCounts>,
) -> usize {
    let mirrors = remote_mirrors(sessions);
    let mut kids_of: HashMap<&str, Vec<&SessionSummary>> = HashMap::new();

    for s in sessions {
        if !not_advisor(s) || is_stream(s) || s.archived || s.pinned {
            continue;
        }
        let parent_id = s
            .parent
            .as_deref()
            .or_else(|| mirrors.roots.get(s.id.as_str()).map(|p| p.id.as_str()));
        let Some(parent_id) = parent_id else {
            continue;
        };
        kids_of.entry(parent_id).or_default().push(s);
    }

    // Collect every reachable non-archived, non-pinned subagent under `root_id`.
    let mut descendants: Vec<&SessionSummary> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    seen.insert(root_id);
    let mut queue: Vec<&str> = vec![root_id];
    let mut qi = 0;
    while qi < queue.len() {
        let cur = queue[qi];
        qi += 1;
        if let Some(children) = kids_of.get(cur) {
            for &child in children {
                if seen.insert(child.id.as_str()) {
                    descendants.push(child);
                    queue.push(child.id.as_str());
                }
            }
        }
    }

    if descendants.is_empty() {
        return 0;
    }

    fn is_finished_self(
        s: &SessionSummary,
        activities: &BTreeMap<String, LiveActivity>,
        pending: &BTreeMap<String, PendingCounts>,
    ) -> bool {
        if s.running {
            return false;
        }
        if activities
            .get(&s.id)
            .is_some_and(|act| *act != LiveActivity::Idle)
        {
            return false;
        }
        if pending
            .get(&s.id)
            .is_some_and(|p| p.jobs > 0 || p.ptys > 0 || p.approvals > 0 || p.asks > 0)
        {
            return false;
        }
        if let Some(obs) = s.observed.as_ref() {
            return matches!(
                obs.state,
                ObservedState::Completed | ObservedState::Failed | ObservedState::Cancelled
            );
        }
        true
    }

    fn eligible<'a>(
        s: &'a SessionSummary,
        kids_of: &HashMap<&'a str, Vec<&'a SessionSummary>>,
        activities: &BTreeMap<String, LiveActivity>,
        pending: &BTreeMap<String, PendingCounts>,
        memo: &mut HashMap<&'a str, bool>,
        visiting: &mut HashSet<&'a str>,
    ) -> bool {
        let id = s.id.as_str();
        if let Some(&cached) = memo.get(id) {
            return cached;
        }
        if !visiting.insert(id) {
            return false;
        }
        let ok = is_finished_self(s, activities, pending)
            && kids_of.get(id).is_none_or(|kids| {
                kids.iter()
                    .all(|&kid| eligible(kid, kids_of, activities, pending, memo, visiting))
            });
        visiting.remove(id);
        memo.insert(id, ok);
        ok
    }

    let mut memo: HashMap<&str, bool> = HashMap::new();
    let mut visiting: HashSet<&str> = HashSet::new();
    descendants
        .into_iter()
        .filter(|&s| eligible(s, &kids_of, activities, pending, &mut memo, &mut visiting))
        .count()
}

/// Machine badge name for a sidebar row when connected to a multi-machine mesh (`lib/session-location.ts`).
pub fn row_machine_name(sess: &SessionSummary, mesh: Option<&MeshStatus>) -> Option<String> {
    let mesh = mesh?;
    if !mesh.peers.iter().any(|p| p.id != mesh.self_id) {
        return None;
    }

    let bare = sess
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty() && !a.contains('@'));
    let peer_by_name = bare.and_then(|name| {
        mesh.peers
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    });
    let remote = sess
        .remote_engine
        .as_deref()
        .filter(|id| !id.is_empty());

    let where_node = bare.is_some() && (remote.is_some() || peer_by_name.is_some());
    let where_engine = if where_node {
        remote.or_else(|| peer_by_name.map(|p| p.id.as_str()))
    } else if !sess.here {
        (!sess.owner.is_empty()).then_some(sess.owner.as_str())
    } else {
        None
    };

    let named = remote
        .or_else(|| if where_node { where_engine } else { None })
        .or_else(|| (!sess.here && !sess.owner.is_empty()).then_some(sess.owner.as_str()));

    let engine = named.filter(|id| *id != mesh.self_id.as_str());

    match engine {
        None => (!mesh.self_name.is_empty()).then(|| mesh.self_name.clone()),
        Some(eng_id) => mesh
            .peers
            .iter()
            .find(|p| p.id.as_str() == eng_id)
            .and_then(|p| (!p.name.is_empty()).then(|| p.name.clone())),
    }
}

/// Build the flattened `Vec<Row>` for `SessionList` and the `running_elsewhere` count outside
/// `active_lens`, using a precomputed [`SessionIndex`] (`CONTRACT.md § P.3.3`).
#[allow(clippy::too_many_arguments)]
pub fn build_rows_with_index(
    sessions: &[SessionSummary],
    index: &SessionIndex,
    projects: &[Project],
    active_ids: &BTreeSet<String>,
    lingering: &BTreeMap<String, u64>,
    active_lens: &Lens,
    collapsed_projects: &BTreeSet<String>,
    expanded_roots: &BTreeSet<String>,
    archived_open: bool,
    now_ms: u64,
) -> (Vec<Row>, usize) {
    let running_elsewhere = if active_lens.id == MAIN_ID
        || active_lens.projects.is_none()
        || active_ids.is_empty()
    {
        0
    } else {
        active_ids
            .iter()
            .filter(|id| {
                index.is_root_chat(id)
                    && index
                        .get(id, sessions)
                        .is_some_and(|s| !in_lens(active_lens, s.project.as_deref()))
            })
            .count()
    };

    // Every root chat has `parent.is_none()` and `kind` in `{Chat, Ask}`, so its lens membership
    // depends solely on `s.project` (identical to `filter_sessions_by_lens` followed by `is_root_chat`).
    let mut all: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|s| index.is_root_chat(&s.id) && in_lens(active_lens, s.project.as_deref()))
        .collect();
    all.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.id.cmp(&b.id))
    });

    let hot: Vec<&SessionSummary> = all
        .iter()
        .copied()
        .filter(|s| active_ids.contains(&s.id))
        .collect();

    let mut warm: Vec<&SessionSummary> = all
        .iter()
        .copied()
        .filter(|s| {
            !active_ids.contains(&s.id)
                && lingering.get(&s.id).is_some_and(|&expires| expires > now_ms)
        })
        .collect();
    warm.sort_by(|a, b| {
        let eb = lingering.get(&b.id).copied().unwrap_or(0);
        let ea = lingering.get(&a.id).copied().unwrap_or(0);
        eb.cmp(&ea)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });

    let warm_ids: HashSet<&str> = warm.iter().map(|s| s.id.as_str()).collect();

    let mut rows: Vec<Row> = Vec::new();
    let push_session = |rows: &mut Vec<Row>,
                        section: &str,
                        s: &SessionSummary,
                        in_active: bool,
                        is_lingering: bool| {
        rows.push(Row::Session {
            key: format!("{section}:{}", s.id),
            id: s.id.clone(),
            in_active,
            lingering: is_lingering,
        });
        if expanded_roots.contains(&s.id) {
            rows.push(Row::AgentTree {
                key: format!("tree:{section}:{}", s.id),
                root_id: s.id.clone(),
            });
        }
    };

    if !hot.is_empty() || !warm.is_empty() {
        rows.push(Row::Header {
            key: "hdr:active".to_owned(),
            label: "Active".to_owned(),
        });
        for s in &hot {
            push_session(&mut rows, "active", s, true, false);
        }
        for s in &warm {
            push_session(&mut rows, "active", s, true, true);
        }
    }

    let rest: Vec<&SessionSummary> = all
        .into_iter()
        .filter(|s| !active_ids.contains(&s.id) && !warm_ids.contains(s.id.as_str()))
        .collect();

    let pinned: Vec<&SessionSummary> = rest
        .iter()
        .copied()
        .filter(|s| !s.archived && s.pinned)
        .collect();
    if !pinned.is_empty() {
        rows.push(Row::Header {
            key: "hdr:pinned".to_owned(),
            label: "Pinned".to_owned(),
        });
        for s in &pinned {
            push_session(&mut rows, "pinned", s, false, false);
        }
    }

    // Group remaining non-pinned, non-archived sessions by project without per-session string clones.
    let mut buckets: HashMap<Option<&str>, Vec<&SessionSummary>> = HashMap::new();
    let mut first_seen_named: Vec<&str> = Vec::new();
    let mut seen_named: HashSet<&str> = HashSet::new();
    for &s in &rest {
        if s.archived || s.pinned {
            continue;
        }
        let proj = s.project.as_deref();
        if let Some(name) = proj
            && seen_named.insert(name)
        {
            first_seen_named.push(name);
        }
        buckets.entry(proj).or_default().push(s);
    }

    // Order named project buckets by `projects` list order first, then any remaining implicit
    // project names in first-seen (newest-updated) order, with `Ungrouped` (`None`) last.
    let mut ordered_buckets: Vec<(Option<&str>, Vec<&SessionSummary>)> = Vec::new();
    let mut emitted_names: HashSet<&str> = HashSet::new();
    for p in projects {
        let name = p.name.as_str();
        if !emitted_names.insert(name) {
            continue;
        }
        if let Some(list) = buckets.remove(&Some(name)) {
            ordered_buckets.push((Some(name), list));
        }
    }
    for name in first_seen_named {
        if !emitted_names.insert(name) {
            continue;
        }
        if let Some(list) = buckets.remove(&Some(name)) {
            ordered_buckets.push((Some(name), list));
        }
    }
    let has_ungrouped = if let Some(list) = buckets.remove(&None) {
        ordered_buckets.push((None, list));
        true
    } else {
        false
    };

    let grouped = ordered_buckets.len() > 1 || (!has_ungrouped && !ordered_buckets.is_empty());
    let effective_now_ms = if now_ms != 0 {
        now_ms
    } else {
        crate::composer_meta::money::now_ms()
    };
    let offset_ms = crate::bg::local_utc_offset_ms(effective_now_ms as i64);
    let local_now = effective_now_ms as i64 + offset_ms;
    let start_of_today = local_now.div_euclid(DAY_MS) * DAY_MS - offset_ms;

    for (project, list) in ordered_buckets {
        let proj_key = project.unwrap_or("");
        if grouped {
            let collapsed = collapsed_projects.contains(proj_key);
            let running = list
                .iter()
                .filter(|s| active_ids.contains(&s.id) || s.running)
                .count();
            rows.push(Row::Project {
                key: format!("proj:{proj_key}"),
                name: project.map(str::to_owned),
                count: list.len(),
                running,
                collapsed,
            });
            if collapsed {
                continue;
            }
        }
        let mut last_label = "";
        for s in list {
            let label = day_group_from_today(&s.updated_at, start_of_today);
            if label != last_label {
                last_label = label;
                rows.push(Row::Header {
                    key: format!("hdr:day:{proj_key}:{label}"),
                    label: label.to_owned(),
                });
            }
            push_session(&mut rows, "sess", s, false, false);
        }
    }

    let archived: Vec<&SessionSummary> = rest.into_iter().filter(|s| s.archived).collect();
    if !archived.is_empty() {
        rows.push(Row::ArchivedToggle {
            key: "archived:toggle".to_owned(),
            count: archived.len(),
            open: archived_open,
        });
        if archived_open {
            for s in &archived {
                push_session(&mut rows, "arch", s, false, false);
            }
        }
    }

    (rows, running_elsewhere)
}

/// Build the flattened `Vec<Row>` for `SessionList` and the `running_elsewhere` count outside `active_lens`.
#[allow(clippy::too_many_arguments)]
pub fn build_rows(
    sessions: &[SessionSummary],
    projects: &[Project],
    active_lens: &Lens,
    collapsed_projects: &BTreeSet<String>,
    archived_open: bool,
    expanded_trees: &BTreeSet<String>,
    active_ids: &BTreeSet<String>,
    lingering: &BTreeMap<String, u64>,
    now_ms: u64,
) -> (Vec<Row>, usize) {
    let index = SessionIndex::build(sessions);
    build_rows_with_index(
        sessions,
        &index,
        projects,
        active_ids,
        lingering,
        active_lens,
        collapsed_projects,
        expanded_trees,
        archived_open,
        now_ms,
    )
}

/// Local UTC offset in milliseconds via Rune's zero-subprocess OS `localtime_r` binding.
/// Returns `0` in headless mode so fixture timestamps in `--scene`/`--snap` remain deterministic
/// across machines and timezones.
pub(crate) fn local_utc_offset_ms() -> i64 {
    crate::bg::local_utc_offset_ms(crate::composer_meta::money::now_ms() as i64)
}

/// Non-blocking local timezone abbreviation (e.g. `"PDT"`, `"EST"`, `"UTC"`), deterministic in headless mode.
pub(crate) fn local_tz_abbr() -> &'static str {
    crate::bg::local_tz_abbr()
}

/// Classify an RFC-3339 / ISO-8601 timestamp into `"Today"`, `"Yesterday"`, `"Previous 7 days"`, or `"Older"`,
/// anchored to local midnight `start_of_today` (matching `new Date(now).setHours(0, 0, 0, 0)` in React).
fn day_group_from_today(iso: &str, start_of_today: i64) -> &'static str {
    let Some(ts_ms) = parse_iso_ms(iso) else {
        return "Older";
    };
    if ts_ms >= start_of_today {
        "Today"
    } else if ts_ms >= start_of_today - DAY_MS {
        "Yesterday"
    } else if ts_ms >= start_of_today - 7 * DAY_MS {
        "Previous 7 days"
    } else {
        "Older"
    }
}

/// Pure-Rust RFC-3339 / ISO-8601 timestamp parser returning Unix epoch milliseconds.
pub(crate) fn parse_iso_ms(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    if b.len() < 19 {
        return None;
    }
    if b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    if !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }

    let year = parse_digits(&b[0..4])? as i64;
    let month = parse_digits(&b[5..7])? as u32;
    let day = parse_digits(&b[8..10])? as u32;
    let hour = parse_digits(&b[11..13])? as i64;
    let minute = parse_digits(&b[14..16])? as i64;
    let second = parse_digits(&b[17..19])? as i64;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let mut idx = 19;
    let mut millis: i64 = 0;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        let frac_start = idx;
        let mut scale = 100;
        while idx < b.len() && b[idx].is_ascii_digit() {
            if scale > 0 {
                millis += i64::from(b[idx] - b'0') * scale;
                scale /= 10;
            }
            idx += 1;
        }
        if idx == frac_start {
            return None;
        }
    }

    let mut tz_offset_ms: i64 = 0;
    if idx < b.len() {
        match b[idx] {
            b'Z' | b'z' => {}
            b'+' | b'-' => {
                let sign: i64 = if b[idx] == b'+' { 1 } else { -1 };
                idx += 1;
                if idx + 2 > b.len() {
                    return None;
                }
                let tz_h = parse_digits(&b[idx..idx + 2])? as i64;
                idx += 2;
                let tz_m = if idx < b.len() && b[idx] == b':' {
                    idx += 1;
                    if idx + 2 > b.len() {
                        return None;
                    }
                    parse_digits(&b[idx..idx + 2])? as i64
                } else if idx + 2 <= b.len() && b[idx].is_ascii_digit() {
                    parse_digits(&b[idx..idx + 2])? as i64
                } else {
                    0
                };
                tz_offset_ms = sign * (tz_h * 3_600_000 + tz_m * 60_000);
            }
            _ => return None,
        }
    }

    let days = days_from_civil(year, month, day);
    let secs = hour * 3_600 + minute * 60 + second;
    Some(days * DAY_MS + secs * 1_000 + millis - tz_offset_ms)
}

fn parse_digits(bytes: &[u8]) -> Option<u32> {
    let mut acc: u32 = 0;
    for &ch in bytes {
        if !ch.is_ascii_digit() {
            return None;
        }
        acc = acc * 10 + u32::from(ch - b'0');
    }
    Some(acc)
}

/// Howard Hinnant's civil-to-epoch-days algorithm (days since 1970-01-01).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}
