//! Auto-archive of inactive chats and finished subagents (`agent.auto_archive`):
//! - A root chat whose whole tree has had no event for `after` (default `14d`)
//!   is archived the way the sidebar's Archive action does it
//!   ([`crate::ArchiveSession`]), so it can be unarchived.
//! - A finished child session (subagent) with no live jobs, PTYs, reminders,
//!   waits, checked-out tasks, or live children that has been idle for
//!   `subagents_after` (default `24h`) is archived automatically using the same
//!   session archive flag.
//!
//! This module holds the config, the duration parsing, the checked-out task
//! hook, and the pure eligibility rules; the hourly sweep and bulk action live
//! on the supervisor.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{SessionKind, SessionSummary};

/// The shortest `after` accepted: one hour (Settings offers hours and days).
pub const MIN_AFTER: Duration = Duration::from_secs(3600);
/// `after` when unset: 14 days.
pub const DEFAULT_AFTER: Duration = Duration::from_secs(14 * 86_400);
/// `subagents_after` when unset: 24 hours.
pub const DEFAULT_SUBAGENTS_AFTER: Duration = Duration::from_secs(24 * 3600);

fn default_subagents_after() -> Duration {
    DEFAULT_SUBAGENTS_AFTER
}

/// `agent.auto_archive`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoArchiveConfig {
    /// Archive inactive chats and finished subagents at all. Default on.
    pub enabled: bool,
    /// How long a chat's tree must have had no event before it is archived:
    /// a humantime string such as `14d` or `36h`, at least `1h`. Default `14d`.
    #[serde(serialize_with = "ser_after", deserialize_with = "de_after")]
    pub after: Duration,
    /// How long a finished subagent child must be idle before it is archived
    /// automatically: a humantime string such as `24h` or `1d` (`0s` disables
    /// subagent auto-archive). Default `24h`.
    #[serde(
        default = "default_subagents_after",
        serialize_with = "ser_subagents_after",
        deserialize_with = "de_subagents_after"
    )]
    pub subagents_after: Duration,
}

impl Default for AutoArchiveConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            after: DEFAULT_AFTER,
            subagents_after: DEFAULT_SUBAGENTS_AFTER,
        }
    }
}

/// Parse `agent.auto_archive.after`: `14d`, `36h`, `2w`, `90m`, … (humantime),
/// at least [`MIN_AFTER`].
pub fn parse_after(s: &str) -> Result<Duration, String> {
    let d = humantime::parse_duration(s.trim()).map_err(|e| format!("duration `{s}`: {e}"))?;
    check_after(d)
}

/// `d` when it is at least [`MIN_AFTER`].
pub fn check_after(d: Duration) -> Result<Duration, String> {
    if d < MIN_AFTER {
        return Err("auto-archive needs at least 1 hour".into());
    }
    Ok(d)
}

/// Parse `agent.auto_archive.subagents_after`: `24h`, `1d`, `30m`, … (humantime),
/// or `"0"` / `"0s"` to disable automatic subagent archiving.
pub fn parse_subagents_after(s: &str) -> Result<Duration, String> {
    let trimmed = s.trim();
    if trimmed == "0" {
        return Ok(Duration::ZERO);
    }
    humantime::parse_duration(trimmed).map_err(|e| format!("duration `{s}`: {e}"))
}

/// `after` as config.yaml writes it: `14d` for whole days, `36h` for whole
/// hours, humantime otherwise.
pub fn format_after(d: Duration) -> String {
    let s = d.as_secs();
    if s > 0 && s.is_multiple_of(86_400) && d.subsec_nanos() == 0 {
        format!("{}d", s / 86_400)
    } else if s > 0 && s.is_multiple_of(3600) && d.subsec_nanos() == 0 {
        format!("{}h", s / 3600)
    } else {
        humantime::format_duration(d).to_string().replace(' ', "")
    }
}

/// `subagents_after` as config.yaml writes it: `"0s"` when disabled, else
/// `24h` / whole hours up to 24h / [`format_after`].
pub fn format_subagents_after(d: Duration) -> String {
    if d.is_zero() {
        return "0s".into();
    }
    if d == DEFAULT_SUBAGENTS_AFTER {
        return "24h".into();
    }
    format_after(d)
}

fn ser_after<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&format_after(*d))
}

fn de_after<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
    let s = String::deserialize(d)?;
    parse_after(&s).map_err(serde::de::Error::custom)
}

fn ser_subagents_after<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&format_subagents_after(*d))
}

fn de_subagents_after<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
    let s = String::deserialize(d)?;
    parse_subagents_after(&s).map_err(serde::de::Error::custom)
}

/// Result of [`crate::ArchiveFinishedSubagents`] / `archive_finished_subagents`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ArchiveFinishedSubagentsResult {
    /// Session IDs of the subagent children archived by this call.
    pub archived: Vec<SessionId>,
    /// Number of subagent children archived (`archived.len()`).
    pub count: usize,
    /// Number of non-archived subagent children left untouched because they
    /// are still running, waiting, holding live jobs/PTYs/reminders/checkouts,
    /// or have live descendants.
    pub skipped_live: usize,
}

/// Hook registered by `tasks` so auto-archive and bulk subagent archive never
/// archive a session that holds an active (non-orphaned) task checkout.
#[async_trait::async_trait]
pub trait CheckedOutSessionsProvider: Send + Sync {
    /// Every `SessionId` holding an active task checkout right now, or `None`
    /// if the tasks store could not be queried (callers fail closed).
    async fn checked_out_sessions(&self) -> Option<HashSet<SessionId>>;
}

static CHECKED_OUT_PROVIDER: RwLock<Option<Arc<dyn CheckedOutSessionsProvider>>> =
    RwLock::new(None);

/// Register (or replace) the [`CheckedOutSessionsProvider`] (called by `tasks`).
pub fn register_checked_out_sessions_provider(provider: Arc<dyn CheckedOutSessionsProvider>) {
    *CHECKED_OUT_PROVIDER
        .write()
        .unwrap_or_else(|p| p.into_inner()) = Some(provider);
}

/// Query the registered [`CheckedOutSessionsProvider`] within `timeout`.
/// When no provider is registered (e.g. `tasks` plugin absent), returns an
/// empty set; when a registered provider errors or times out, returns `None`
/// so callers fail closed.
pub(crate) async fn query_checked_out_sessions(timeout: Duration) -> Option<HashSet<SessionId>> {
    let provider = CHECKED_OUT_PROVIDER
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let Some(provider) = provider else {
        return Some(HashSet::new());
    };
    tokio::time::timeout(timeout, provider.checked_out_sessions())
        .await
        .ok()
        .flatten()
}

/// One root chat as the sweep sees it: the root's own flags plus what its
/// whole tree (the root and every descendant) says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The root session.
    pub root: SessionId,
    /// The latest `updated_at` (the sidebar's activity order) across the tree.
    pub last_activity: DateTime<Utc>,
    /// The root is an agent's desk.
    pub desk: bool,
    /// The root is pinned.
    pub pinned: bool,
    /// The root (so the tree) is archived already.
    pub archived: bool,
    /// This engine owns the root; another engine sweeps its own.
    pub here: bool,
    /// Some member runs a turn, waits on an approval or a reply, has a queued
    /// spawn, or holds a live job, PTY or reminder.
    pub busy: bool,
}

/// How long `c` has been inactive when the sweep should archive it now;
/// `None` when it stays.
pub fn eligible(cfg: &AutoArchiveConfig, c: &Candidate, now: DateTime<Utc>) -> Option<Duration> {
    if !cfg.enabled || c.archived || c.desk || c.pinned || !c.here || c.busy {
        return None;
    }
    let age = (now - c.last_activity).to_std().ok()?;
    (age >= cfg.after).then_some(age)
}

/// Every member of `rows` (every session, children included) mapped to its
/// root: a root to itself, a child, grandchild, … to the root up its `parent`
/// chain. A child whose root is not in `rows` is absent; so is a cycle.
pub fn root_of_each(rows: &[SessionSummary]) -> HashMap<SessionId, SessionId> {
    let parent: HashMap<SessionId, Option<SessionId>> =
        rows.iter().map(|r| (r.id, r.parent)).collect();
    let root_of = |mut id: SessionId| -> Option<SessionId> {
        let mut seen = HashSet::new();
        loop {
            if !seen.insert(id) {
                return None;
            }
            match parent.get(&id)? {
                None => return Some(id),
                Some(p) => id = *p,
            }
        }
    };
    rows.iter()
        .filter_map(|r| Some((r.id, root_of(r.id)?)))
        .collect()
}

/// Group `rows` (every session, children included, as `list_sessions` reads
/// them) into one [`Candidate`] per root. `busy` says whether one session is
/// busy. A child whose root is not in `rows` is skipped; so is a cycle.
pub fn candidates(rows: &[SessionSummary], busy: impl Fn(SessionId) -> bool) -> Vec<Candidate> {
    let root_of = root_of_each(rows);
    let mut out: HashMap<SessionId, Candidate> = rows
        .iter()
        .filter(|r| r.parent.is_none())
        .map(|r| {
            (
                r.id,
                Candidate {
                    root: r.id,
                    last_activity: r.updated_at,
                    desk: r.desk.is_some(),
                    pinned: r.pinned,
                    archived: r.archived,
                    here: r.here,
                    busy: busy(r.id),
                },
            )
        })
        .collect();
    for r in rows.iter().filter(|r| r.parent.is_some()) {
        let Some(c) = root_of.get(&r.id).and_then(|root| out.get_mut(root)) else {
            continue;
        };
        c.last_activity = c.last_activity.max(r.updated_at);
        c.busy |= busy(r.id);
    }
    let mut out: Vec<Candidate> = out.into_values().collect();
    out.sort_by_key(|c| c.last_activity);
    out
}

/// One subagent child session as the auto-archive sweep (or bulk archive) sees
/// it, rolled up with its non-archived descendant subtree's liveness and idle
/// timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildCandidate {
    /// The child session id.
    pub session: SessionId,
    /// Its direct parent.
    pub parent: SessionId,
    /// Its top-level root (when resolvable from the rows passed in).
    pub root: Option<SessionId>,
    /// Depth below the root (`1` = direct child, `2` = grandchild, …).
    pub depth: usize,
    /// Latest idle timestamp (`max(updated_at, finished_at)`) across this child
    /// and its non-archived descendants.
    pub last_activity: DateTime<Utc>,
    /// Whether this child has finished (final message delivered or stopped,
    /// and not suspended/interrupted/active-observed).
    pub finished: bool,
    /// Already archived (own flag or inherited from root).
    pub archived: bool,
    /// Pinned by the user.
    pub pinned: bool,
    /// Owned by this engine (or local private store).
    pub here: bool,
    /// Running, waiting, holding live jobs/PTYs/reminders/waits/checked-out
    /// tasks, OR has any non-archived descendant that is busy or unfinished.
    pub busy: bool,
}

/// Idle timestamp of one row: the later of `updated_at` and `finished_at`.
fn row_idle_at(r: &SessionSummary) -> DateTime<Utc> {
    r.finished_at.map_or(r.updated_at, |f| f.max(r.updated_at))
}

/// Whether `r` is a subagent child session eligible for child archiving rules
/// (excludes roots, desk parallel streams, advisors, and system sessions).
pub fn is_subagent_row(r: &SessionSummary) -> bool {
    r.parent.is_some()
        && !matches!(
            r.kind,
            SessionKind::Stream | SessionKind::Advisor | SessionKind::System
        )
}

/// Build one [`ChildCandidate`] per subagent row in `rows`, rolling up
/// non-archived descendants so a child with a live or unfinished descendant is
/// marked `busy`, and its `last_activity` reflects the most recent activity in
/// its non-archived subtree.
///
/// Returned leaves-first (`depth` descending, then `last_activity` ascending).
pub fn child_candidates(
    rows: &[SessionSummary],
    finished: impl Fn(&SessionSummary) -> bool,
    busy: impl Fn(&SessionSummary) -> bool,
) -> Vec<ChildCandidate> {
    let root_of = root_of_each(rows);
    let by_id: HashMap<SessionId, &SessionSummary> = rows.iter().map(|r| (r.id, r)).collect();
    let mut children_by_parent: HashMap<SessionId, Vec<SessionId>> = HashMap::new();
    for r in rows {
        if let Some(p) = r.parent {
            children_by_parent.entry(p).or_default().push(r.id);
        }
    }
    let depth_of = |mut id: SessionId| -> usize {
        let mut d = 0usize;
        let mut seen = HashSet::new();
        while let Some(r) = by_id.get(&id) {
            if !seen.insert(id) {
                break;
            }
            match r.parent {
                Some(p) => {
                    d += 1;
                    id = p;
                }
                None => break,
            }
        }
        d
    };

    let own_finished: HashMap<SessionId, bool> = rows.iter().map(|r| (r.id, finished(r))).collect();
    let own_busy: HashMap<SessionId, bool> = rows.iter().map(|r| (r.id, busy(r))).collect();

    let mut out = Vec::new();
    for r in rows {
        let Some(parent) = r.parent else {
            continue;
        };
        if !is_subagent_row(r) {
            continue;
        }
        let mut subtree_busy = own_busy.get(&r.id).copied().unwrap_or(false);
        let mut subtree_at = row_idle_at(r);
        // Walk non-archived descendants (skip already-archived ones so an
        // archived grandchild never blocks archiving its parent).
        let mut stack = children_by_parent.get(&r.id).cloned().unwrap_or_default();
        let mut visited = HashSet::from([r.id]);
        while let Some(desc_id) = stack.pop() {
            if !visited.insert(desc_id) {
                continue;
            }
            let Some(desc) = by_id.get(&desc_id) else {
                continue;
            };
            if desc.archived || !is_subagent_row(desc) {
                continue;
            }
            subtree_at = subtree_at.max(row_idle_at(desc));
            if own_busy.get(&desc_id).copied().unwrap_or(false)
                || !own_finished.get(&desc_id).copied().unwrap_or(false)
            {
                subtree_busy = true;
            }
            if let Some(next) = children_by_parent.get(&desc_id) {
                stack.extend(next.iter().copied());
            }
        }
        out.push(ChildCandidate {
            session: r.id,
            parent,
            root: root_of.get(&r.id).copied(),
            depth: depth_of(r.id),
            last_activity: subtree_at,
            finished: own_finished.get(&r.id).copied().unwrap_or(false),
            archived: r.archived,
            pinned: r.pinned,
            here: r.here,
            busy: subtree_busy,
        });
    }
    // Leaves-first so grandchildren archive before their parent child.
    out.sort_by(|a, b| {
        b.depth
            .cmp(&a.depth)
            .then_with(|| a.last_activity.cmp(&b.last_activity))
    });
    out
}

/// How long `c` has been idle when the automatic sweep should archive it now;
/// `None` when it stays.
pub fn child_eligible(
    cfg: &AutoArchiveConfig,
    c: &ChildCandidate,
    now: DateTime<Utc>,
) -> Option<Duration> {
    if !cfg.enabled
        || cfg.subagents_after.is_zero()
        || c.archived
        || c.pinned
        || !c.here
        || !c.finished
        || c.busy
    {
        return None;
    }
    let age = (now - c.last_activity).to_std().ok()?;
    (age >= cfg.subagents_after).then_some(age)
}

/// Whether `c` should be archived by an explicit bulk action
/// (`archive_finished_subagents`), ignoring the automatic idle delay.
pub fn child_eligible_bulk(c: &ChildCandidate) -> bool {
    !c.archived && !c.pinned && c.here && c.finished && !c.busy
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> AutoArchiveConfig {
        AutoArchiveConfig::default()
    }

    fn now() -> DateTime<Utc> {
        "2026-11-24T12:00:00Z".parse().unwrap()
    }

    fn idle(days: i64) -> Candidate {
        Candidate {
            root: SessionId::new(),
            last_activity: now() - chrono::Duration::days(days),
            desk: false,
            pinned: false,
            archived: false,
            here: true,
            busy: false,
        }
    }

    #[test]
    fn defaults_are_on_after_fourteen_days() {
        let c = cfg();
        assert!(c.enabled);
        assert_eq!(c.after, Duration::from_secs(14 * 86_400));
        let parsed: AutoArchiveConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, c);
    }

    #[test]
    fn parses_days_and_hours() {
        assert_eq!(
            parse_after("14d").unwrap(),
            Duration::from_secs(14 * 86_400)
        );
        assert_eq!(parse_after("36h").unwrap(), Duration::from_secs(36 * 3600));
        assert_eq!(parse_after(" 1h ").unwrap(), MIN_AFTER);
        assert!(parse_after("59m").is_err());
        assert!(parse_after("soon").is_err());
        assert!(parse_after("").is_err());
        let c: AutoArchiveConfig =
            serde_json::from_str(r#"{"enabled": false, "after": "36h"}"#).unwrap();
        assert_eq!(
            (c.enabled, c.after),
            (false, Duration::from_secs(36 * 3600))
        );
        assert!(serde_json::from_str::<AutoArchiveConfig>(r#"{"after": "10m"}"#).is_err());
    }

    #[test]
    fn formats_days_then_hours() {
        assert_eq!(format_after(Duration::from_secs(14 * 86_400)), "14d");
        assert_eq!(format_after(Duration::from_secs(36 * 3600)), "36h");
        assert_eq!(format_after(Duration::from_secs(48 * 3600)), "2d");
        assert_eq!(format_after(Duration::from_secs(5400)), "1h30m");
        for d in ["14d", "36h", "1h30m"] {
            assert_eq!(format_after(parse_after(d).unwrap()), d);
        }
    }

    #[test]
    fn enabled_switch_gates_everything() {
        let c = idle(30);
        assert_eq!(
            eligible(&cfg(), &c, now()),
            Some(Duration::from_secs(30 * 86_400))
        );
        let off = AutoArchiveConfig {
            enabled: false,
            ..cfg()
        };
        assert_eq!(eligible(&off, &c, now()), None);
    }

    #[test]
    fn threshold_is_inclusive() {
        let at = idle(14);
        assert!(eligible(&cfg(), &at, now()).is_some());
        let just_under = Candidate {
            last_activity: at.last_activity + chrono::Duration::seconds(1),
            ..at.clone()
        };
        assert_eq!(eligible(&cfg(), &just_under, now()), None);
        // Activity after `now` (a skewed clock) is never stale.
        let future = Candidate {
            last_activity: now() + chrono::Duration::hours(1),
            ..at
        };
        assert_eq!(eligible(&cfg(), &future, now()), None);
        let hours = AutoArchiveConfig {
            after: Duration::from_secs(36 * 3600),
            ..cfg()
        };
        assert!(eligible(&hours, &idle(2), now()).is_some());
        assert!(eligible(&hours, &idle(1), now()).is_none());
    }

    #[test]
    fn desks_pins_running_remote_and_archived_stay() {
        let c = idle(30);
        for kept in [
            Candidate {
                desk: true,
                ..c.clone()
            },
            Candidate {
                pinned: true,
                ..c.clone()
            },
            Candidate {
                busy: true,
                ..c.clone()
            },
            Candidate {
                here: false,
                ..c.clone()
            },
            Candidate {
                archived: true,
                ..c.clone()
            },
        ] {
            assert_eq!(eligible(&cfg(), &kept, now()), None, "{kept:?}");
        }
    }

    fn row(id: SessionId, parent: Option<SessionId>, days: i64) -> SessionSummary {
        let mut r: SessionSummary = serde_json::from_value(serde_json::json!({
            "id": id,
            "created_at": now() - chrono::Duration::days(60),
            "updated_at": now() - chrono::Duration::days(days),
            "title": "t",
            "model": "m",
        }))
        .unwrap();
        r.parent = parent;
        r
    }

    #[test]
    fn a_tree_is_as_recent_and_busy_as_its_most_active_member() {
        let (root, child, grandchild, other) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );
        let orphan = SessionId::new();
        let rows = vec![
            row(root, None, 30),
            row(child, Some(root), 20),
            row(grandchild, Some(child), 3),
            row(other, None, 40),
            row(orphan, Some(SessionId::new()), 1),
        ];
        let got = candidates(&rows, |id| id == grandchild);
        assert_eq!(got.len(), 2, "one per root; the orphan has none");
        let tree = got.iter().find(|c| c.root == root).unwrap();
        assert_eq!(tree.last_activity, now() - chrono::Duration::days(3));
        assert!(tree.busy);
        assert_eq!(eligible(&cfg(), tree, now()), None);
        let lone = got.iter().find(|c| c.root == other).unwrap();
        assert!(!lone.busy);
        assert!(eligible(&cfg(), lone, now()).is_some());
    }

    #[test]
    fn subagents_after_defaults_to_24h_and_parses() {
        let c = cfg();
        assert_eq!(c.subagents_after, Duration::from_secs(24 * 3600));
        assert_eq!(format_subagents_after(c.subagents_after), "24h");
        assert_eq!(
            parse_subagents_after("24h").unwrap(),
            Duration::from_secs(24 * 3600)
        );
        assert_eq!(
            parse_subagents_after("1d").unwrap(),
            Duration::from_secs(24 * 3600)
        );
        assert_eq!(
            parse_subagents_after("30m").unwrap(),
            Duration::from_secs(1800)
        );
        assert_eq!(parse_subagents_after("0").unwrap(), Duration::ZERO);
        assert_eq!(parse_subagents_after("0s").unwrap(), Duration::ZERO);
        assert_eq!(format_subagents_after(Duration::ZERO), "0s");
        assert!(parse_subagents_after("nope").is_err());

        let parsed: AutoArchiveConfig =
            serde_json::from_str(r#"{"subagents_after": "12h"}"#).unwrap();
        assert_eq!(parsed.subagents_after, Duration::from_secs(12 * 3600));
        assert_eq!(parsed.after, DEFAULT_AFTER);
        assert!(parsed.enabled);

        let disabled: AutoArchiveConfig =
            serde_json::from_str(r#"{"subagents_after": "0s"}"#).unwrap();
        assert_eq!(disabled.subagents_after, Duration::ZERO);
    }

    #[test]
    fn child_eligibility_respects_delay_finished_and_busy_subtree() {
        let (root, done_old, done_recent, parent_live_gc, live_gc, parent_done_gc, done_gc, stream) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );
        let mut r_done_recent = row(done_recent, Some(root), 0);
        r_done_recent.updated_at = now() - chrono::Duration::hours(2);
        r_done_recent.finished_at = Some(now() - chrono::Duration::hours(2));

        let mut r_done_old = row(done_old, Some(root), 2);
        r_done_old.finished_at = Some(now() - chrono::Duration::hours(25));

        let mut r_stream = row(stream, Some(root), 5);
        r_stream.kind = SessionKind::Stream;

        let rows = vec![
            row(root, None, 0),
            r_done_old,
            r_done_recent,
            row(parent_live_gc, Some(root), 5),
            row(live_gc, Some(parent_live_gc), 5),
            row(parent_done_gc, Some(root), 3),
            row(done_gc, Some(parent_done_gc), 2),
            r_stream,
        ];
        let cands = child_candidates(&rows, |r| r.id != live_gc, |r| r.id == live_gc);
        // Desk streams are excluded from child candidates.
        assert!(cands.iter().all(|c| c.session != stream));

        // Leaves-first order: depth-2 grandchildren precede depth-1 children.
        let pos = |id: SessionId| cands.iter().position(|c| c.session == id).unwrap();
        assert!(pos(done_gc) < pos(parent_done_gc));

        let by_id = |id: SessionId| cands.iter().find(|c| c.session == id).unwrap();
        assert!(child_eligible(&cfg(), by_id(done_old), now()).is_some());
        assert!(child_eligible(&cfg(), by_id(done_recent), now()).is_none());
        assert!(
            child_eligible_bulk(by_id(done_recent)),
            "bulk ignores 24h delay"
        );
        assert!(
            by_id(parent_live_gc).busy,
            "live grandchild marks parent busy"
        );
        assert!(child_eligible(&cfg(), by_id(parent_live_gc), now()).is_none());
        assert!(!child_eligible_bulk(by_id(parent_live_gc)));
        assert!(!child_eligible_bulk(by_id(live_gc)));
        assert!(child_eligible(&cfg(), by_id(done_gc), now()).is_some());
        assert!(child_eligible(&cfg(), by_id(parent_done_gc), now()).is_some());

        // `subagents_after = 0s` disables child auto-archive only.
        let off = AutoArchiveConfig {
            subagents_after: Duration::ZERO,
            ..cfg()
        };
        assert!(child_eligible(&off, by_id(done_old), now()).is_none());
        assert!(child_eligible_bulk(by_id(done_old)));
    }
}
