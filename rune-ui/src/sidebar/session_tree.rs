//! Pure session tree, remote-root mirror folding, machine placement, and row-bucketing algorithms.
//!
//! Ports `lib/session-tree.ts`, `lib/remote-roots.ts`, `lib/session-location.ts`,
//! `lib/remote-model.ts`, and `SessionList.tsx` row bucketing / lens filtering.
//! Owned by the `sidebar-store` lane.

use std::collections::{BTreeMap, BTreeSet};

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

/// Resolved remote-root mirror pairing (`lib/remote-roots.ts`).
///
/// When a subagent proxy (`parent.is_some()` with `remote_session = Some(r_id)`) points at a
/// replicated root row `r` (`r.parent.is_none()`), `r` is folded under the proxy rather than
/// shown as a duplicate top-level chat.
struct RemoteMirrors<'a> {
    by_id: BTreeMap<&'a str, &'a SessionSummary>,
    /// Mirrored remote root id -> first proxy claiming it.
    roots: BTreeMap<&'a str, &'a SessionSummary>,
    /// Proxy id -> its mirrored remote root.
    proxies: BTreeMap<&'a str, &'a SessionSummary>,
}

fn remote_mirrors<'a>(sessions: &'a [SessionSummary]) -> RemoteMirrors<'a> {
    let mut by_id: BTreeMap<&'a str, &'a SessionSummary> = BTreeMap::new();
    for s in sessions {
        by_id.insert(s.id.as_str(), s);
    }

    let mut roots: BTreeMap<&'a str, &'a SessionSummary> = BTreeMap::new();
    let mut proxies: BTreeMap<&'a str, &'a SessionSummary> = BTreeMap::new();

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

fn is_root_chat_with_mirrors(sess: &SessionSummary, mirrors: &RemoteMirrors<'_>) -> bool {
    sess.parent.is_none()
        && sess.desk.is_none()
        && is_chat_kind(sess.kind)
        && not_study(sess)
        && !mirrors.roots.contains_key(sess.id.as_str())
}

fn root_of_with_mirrors<'a>(id: &'a str, mirrors: &RemoteMirrors<'a>) -> &'a str {
    let mut cur = id;
    let mut visited: BTreeSet<&'a str> = BTreeSet::new();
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

fn subtrees_with_mirrors(
    sessions: &[SessionSummary],
    mirrors: &RemoteMirrors<'_>,
) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for s in sessions {
        if s.parent.is_none() || !not_advisor(s) || (s.archived && !is_stream(s)) {
            continue;
        }
        let root = root_of_with_mirrors(s.id.as_str(), mirrors);
        if root == s.id.as_str() {
            continue;
        }
        out.entry(root.to_owned()).or_default().push(s.id.clone());
    }
    out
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

/// Filter `sessions` to those whose root session belongs to `lens` (`filterSessionsByLens`).
fn filter_sessions_by_lens<'a>(
    sessions: &'a [SessionSummary],
    lens: &Lens,
) -> Vec<&'a SessionSummary> {
    let visible: Vec<&'a SessionSummary> = sessions
        .iter()
        .filter(|s| s.kind != SessionKind::System)
        .collect();
    if lens.id == MAIN_ID || lens.projects.is_none() {
        return visible;
    }

    let mut by_id: BTreeMap<&'a str, &'a SessionSummary> = BTreeMap::new();
    for &s in &visible {
        by_id.insert(s.id.as_str(), s);
    }

    visible
        .into_iter()
        .filter(|s| {
            let mut visited: BTreeSet<&'a str> = BTreeSet::new();
            let mut cur: Option<&'a SessionSummary> = Some(*s);
            let mut root_project: Option<&'a str> = None;
            while let Some(node) = cur {
                if let Some(proj) = node.project.as_deref() {
                    root_project = Some(proj);
                    break;
                }
                let Some(parent_id) = node.parent.as_deref() else {
                    break;
                };
                if !visited.insert(node.id.as_str()) || visited.contains(parent_id) {
                    break;
                }
                cur = by_id.get(parent_id).copied();
            }
            in_lens(lens, root_project)
        })
        .collect()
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
    let mirrors = remote_mirrors(sessions);
    !mirrors.roots.contains_key(sess.id.as_str())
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
    let mirrors = remote_mirrors(sessions);
    subtrees_with_mirrors(sessions, &mirrors)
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

/// Root session ids that are currently active (running, waiting, or with live jobs/PTYs/reminders/children).
pub fn active_roots(
    sessions: &[SessionSummary],
    activities: &BTreeMap<String, LiveActivity>,
    pending: &BTreeMap<String, PendingCounts>,
) -> BTreeSet<String> {
    let mirrors = remote_mirrors(sessions);
    let subs = subtrees_with_mirrors(sessions, &mirrors);
    let mut active = BTreeSet::new();

    for s in sessions {
        if !is_root_chat_with_mirrors(s, &mirrors) {
            continue;
        }
        let self_active = is_session_running(s, activities, pending);
        let child_active = !self_active
            && subs.get(&s.id).is_some_and(|descendants| {
                descendants.iter().any(|child_id| {
                    let direct = mirrors
                        .by_id
                        .get(child_id.as_str())
                        .is_some_and(|child| is_session_running(child, activities, pending));
                    let mirrored = !direct
                        && mirrors
                            .proxies
                            .get(child_id.as_str())
                            .is_some_and(|remote| is_session_running(remote, activities, pending));
                    direct || mirrored
                })
            });
        if self_active || child_active {
            active.insert(s.id.clone());
        }
    }

    active
}

/// Count of non-archived finished subagents under `root_id` eligible for `archive_finished_subagents`.
pub fn finished_subagent_count(
    root_id: &str,
    sessions: &[SessionSummary],
    activities: &BTreeMap<String, LiveActivity>,
    pending: &BTreeMap<String, PendingCounts>,
) -> usize {
    let mirrors = remote_mirrors(sessions);
    let mut kids_of: BTreeMap<&str, Vec<&SessionSummary>> = BTreeMap::new();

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
    let mut seen: BTreeSet<&str> = BTreeSet::new();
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
        kids_of: &BTreeMap<&'a str, Vec<&'a SessionSummary>>,
        activities: &BTreeMap<String, LiveActivity>,
        pending: &BTreeMap<String, PendingCounts>,
        memo: &mut BTreeMap<&'a str, bool>,
        visiting: &mut BTreeSet<&'a str>,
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

    let mut memo: BTreeMap<&str, bool> = BTreeMap::new();
    let mut visiting: BTreeSet<&str> = BTreeSet::new();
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
    let mirrors = remote_mirrors(sessions);

    let running_elsewhere = if active_lens.id == MAIN_ID
        || active_lens.projects.is_none()
        || active_ids.is_empty()
    {
        0
    } else {
        sessions
            .iter()
            .filter(|s| {
                is_root_chat_with_mirrors(s, &mirrors)
                    && active_ids.contains(&s.id)
                    && !in_lens(active_lens, s.project.as_deref())
            })
            .count()
    };

    let visible = filter_sessions_by_lens(sessions, active_lens);
    let mut all: Vec<&SessionSummary> = visible
        .into_iter()
        .filter(|s| is_root_chat_with_mirrors(s, &mirrors))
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

    let warm_ids: BTreeSet<&str> = warm.iter().map(|s| s.id.as_str()).collect();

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
        if expanded_trees.contains(&s.id) {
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

    // Group remaining non-pinned, non-archived sessions by project.
    let mut buckets: BTreeMap<Option<String>, Vec<&SessionSummary>> = BTreeMap::new();
    let mut first_seen_named: Vec<String> = Vec::new();
    let mut seen_named: BTreeSet<String> = BTreeSet::new();
    for &s in &rest {
        if s.archived || s.pinned {
            continue;
        }
        if let Some(proj) = &s.project {
            if seen_named.insert(proj.clone()) {
                first_seen_named.push(proj.clone());
            }
        }
        buckets.entry(s.project.clone()).or_default().push(s);
    }

    // Order named project buckets by `projects` list order first, then any remaining implicit
    // project names in first-seen (newest-updated) order, with `Ungrouped` (`None`) last.
    let mut ordered_buckets: Vec<(Option<String>, Vec<&SessionSummary>)> = Vec::new();
    let mut emitted_names: BTreeSet<String> = BTreeSet::new();
    for p in projects {
        if !emitted_names.insert(p.name.clone()) {
            continue;
        }
        if let Some(list) = buckets.remove(&Some(p.name.clone())) {
            ordered_buckets.push((Some(p.name.clone()), list));
        }
    }
    for name in first_seen_named {
        if !emitted_names.insert(name.clone()) {
            continue;
        }
        if let Some(list) = buckets.remove(&Some(name.clone())) {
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

    for (project, list) in ordered_buckets {
        let proj_key = project.as_deref().unwrap_or("");
        if grouped {
            let collapsed = collapsed_projects.contains(proj_key);
            let running = list
                .iter()
                .filter(|s| active_ids.contains(&s.id) || s.running)
                .count();
            rows.push(Row::Project {
                key: format!("proj:{proj_key}"),
                name: project.clone(),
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
            let label = day_group(&s.updated_at, effective_now_ms);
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

/// Cached local UTC offset in milliseconds (queried once safely without `unsafe` via `date +%z`).
/// Returns `0` in headless mode so fixture timestamps in `--scene`/`--snap` remain deterministic
/// across machines and timezones.
pub(crate) fn local_utc_offset_ms() -> i64 {
    if rune::is_headless() {
        return 0;
    }
    static OFFSET_MS: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET_MS.get_or_init(|| {
        let Ok(out) = std::process::Command::new("date").arg("+%z").output() else {
            return 0;
        };
        if !out.status.success() {
            return 0;
        }
        let Ok(s) = std::str::from_utf8(&out.stdout) else {
            return 0;
        };
        let b = s.trim().as_bytes();
        if b.len() < 5 {
            return 0;
        }
        let sign: i64 = match b[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return 0,
        };
        let Some(h) = parse_digits(&b[1..3]) else {
            return 0;
        };
        let Some(m) = parse_digits(&b[3..5]) else {
            return 0;
        };
        sign * (i64::from(h) * 3_600_000 + i64::from(m) * 60_000)
    })
}

/// Cached local timezone abbreviation (e.g. `"PDT"`, `"EST"`, `"UTC"`), deterministic in headless mode.
pub(crate) fn local_tz_abbr() -> &'static str {
    if rune::is_headless() {
        return "UTC";
    }
    static TZ_ABBR: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TZ_ABBR.get_or_init(|| {
        std::process::Command::new("date")
            .arg("+%Z")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "UTC".to_owned())
    })
}

/// Classify an RFC-3339 / ISO-8601 timestamp into `"Today"`, `"Yesterday"`, `"Previous 7 days"`, or `"Older"`,
/// anchored to local midnight (matching `new Date(now).setHours(0, 0, 0, 0)` in React).
fn day_group(iso: &str, now_ms: u64) -> &'static str {
    let Some(ts_ms) = parse_iso_ms(iso) else {
        return "Older";
    };
    let offset_ms = local_utc_offset_ms();
    let local_now = now_ms as i64 + offset_ms;
    let start_of_today = local_now.div_euclid(DAY_MS) * DAY_MS - offset_ms;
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
