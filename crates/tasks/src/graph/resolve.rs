//! Pure D6 role resolution for task execution graphs (design 243).
//!
//! Resolves a stage's role to an eligible agent over a local [`RosterSnapshot`]
//! and [`TaskCounts`], without touching actors, SQLite, or graph-file types:
//!
//! 1. Reserved role `"user"` resolves directly to [`Owner::User`].
//! 2. On stage re-entry after a send-back, `previous_holder` is kept when still
//!    eligible (available on the home engine, unpaused, holding the role).
//! 3. Explicit `assign` (`task.assign.get(role)`) wins when eligible and in the
//!    filer's reporting line (`in_line`); [`validate_explicit_assign`] enforces
//!    this rule at filing time.
//! 4. Eligible candidates are searched ring by ring: the filer's subtree (filer
//!    included), then its manager's subtree, walking up to the root; the first
//!    non-empty ring wins. User-filed tasks search the whole roster.
//! 5. Within the winning ring: warm-project agents first (own or reviewed a
//!    task in the same project closed in the last 7 days), then least loaded
//!    (fewest open `todo|doing|review|blocked` tasks owned or reviewed), then
//!    lexicographical name order.
//! 6. No holder → the filer's manager (`manager_of`, or [`Owner::User`] above
//!    the root).

use std::collections::{BTreeMap, BTreeSet};

use crate::{DeskRouter, Owner};

/// Maximum reporting-line hops walked before treating `reports_to` as cyclic.
const MAX_LINE_DEPTH: usize = 32;

/// One agent's role-resolution metadata in a [`RosterSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSnapshot {
    /// Agent name (without `agent:` prefix).
    pub name: String,
    /// Direct manager agent name (`reports_to`), or `None` when reporting to `user`.
    pub reports_to: Option<String>,
    /// Declared graph roles (`roles:` front matter or `roster.theuth.roles`).
    pub roles: Vec<String>,
    /// Whether the agent is paused (`DeskRouter::is_paused`).
    pub paused: bool,
    /// Whether this engine has a valid file for the agent (`DeskRouter::has_agent == Some(true)`).
    pub available: bool,
}

impl AgentSnapshot {
    /// `true` when this agent can take a stage requiring `role`.
    #[must_use]
    pub fn is_eligible_for(&self, role: &str) -> bool {
        self.available && !self.paused && self.roles.iter().any(|r| r == role)
    }
}

/// Point-in-time roster snapshot consumed by [`resolve_role`] and [`validate_explicit_assign`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RosterSnapshot {
    /// Agents keyed by agent name (without `agent:` prefix).
    pub agents: BTreeMap<String, AgentSnapshot>,
}

impl RosterSnapshot {
    /// Build a snapshot from a live [`DeskRouter`].
    #[must_use]
    pub fn from_router(router: &dyn DeskRouter) -> Self {
        let mut agents = BTreeMap::new();
        for name in router.agents() {
            let snap = AgentSnapshot {
                reports_to: router.manager_of(&name).filter(|m| m != "user"),
                roles: router.roles_of(&name),
                paused: router.is_paused(&name),
                available: router.has_agent(&name) == Some(true),
                name: name.clone(),
            };
            agents.insert(name, snap);
        }
        Self { agents }
    }

    /// Direct manager agent name of `agent`, or `None` when above root (`user`) or unknown.
    #[must_use]
    pub fn manager_of(&self, agent: &str) -> Option<&str> {
        self.agents
            .get(agent)
            .and_then(|a| a.reports_to.as_deref())
            .filter(|m| !m.is_empty() && *m != "user")
    }

    /// `true` when `candidate` is `ancestor` or reports to `ancestor` transitively.
    /// Bounded to [`MAX_LINE_DEPTH`] hops with cycle detection (mirrors `Ledger::in_line`).
    #[must_use]
    pub fn in_line(&self, ancestor: &str, candidate: &str) -> bool {
        let mut cur = candidate;
        let mut seen = BTreeSet::new();
        for _ in 0..MAX_LINE_DEPTH {
            if cur == ancestor {
                return true;
            }
            if !seen.insert(cur) {
                return false;
            }
            match self.manager_of(cur) {
                Some(mgr) => cur = mgr,
                None => return false,
            }
        }
        false
    }

    /// Fallback manager owner for `created_by` when no role holder is available (D6 step 4).
    #[must_use]
    pub fn fallback_manager(&self, created_by: &str) -> Owner {
        match filer_agent(created_by) {
            Some(filer) => match self.manager_of(filer) {
                Some(mgr) => Owner::Agent(mgr.to_owned()),
                None => Owner::User,
            },
            None => Owner::User,
        }
    }
}

/// Per-agent load and recent project warmth used for D6 step 3 tie-breaking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskCounts {
    /// Count of open tasks (`todo | doing | review | blocked`) owned or reviewed per agent name.
    pub open_tasks: BTreeMap<String, u32>,
    /// Agent names that own or reviewed a task in the task's `project` closed in the last 7 days.
    pub warm_agents: BTreeSet<String>,
}

/// Inputs to [`resolve_role`].
#[derive(Clone, Debug)]
pub struct ResolveRequest<'a> {
    /// Stage role to resolve (e.g. `"builder"`, `"reviewer"`, or reserved `"user"`).
    pub role: &'a str,
    /// `Task.created_by` (`"user"`, `"user@<client>"`, `"agent:<name>"`, etc.).
    pub created_by: &'a str,
    /// Filer's explicit `assign` entry for `role`, if any.
    pub explicit_assign: Option<&'a Owner>,
    /// Previous holder of this stage on a send-back re-entry, if any.
    pub previous_holder: Option<&'a Owner>,
    /// Roster snapshot at stage entry.
    pub roster: &'a RosterSnapshot,
    /// Open task counts and 7-day project warmth snapshot.
    pub counts: &'a TaskCounts,
}

/// Why [`resolve_role`] picked a holder (243 D6, D13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveReason {
    /// Reserved role `"user"`.
    ReservedUser,
    /// Same holder kept on re-entry after a send-back.
    PreviousHolder,
    /// Filer's explicit `assign`.
    Explicit,
    /// Only eligible candidate in the winning ring.
    SoleCandidate,
    /// Warm in the task's project (closed task in last 7 days).
    WarmProject,
    /// Fewest open tasks among peers.
    LeastLoaded,
    /// Lexicographical name tie-break.
    NameOrder,
    /// No eligible holder found; routed to the filer's manager (or `user` above root).
    NoHolder,
}

impl ResolveReason {
    /// Short label used in D13 `field: "holder"` task events.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ReservedUser => "reserved user",
            Self::PreviousHolder => "previous holder",
            Self::Explicit => "explicit assign",
            Self::SoleCandidate => "sole candidate",
            Self::WarmProject => "warm project",
            Self::LeastLoaded => "least loaded",
            Self::NameOrder => "name order",
            Self::NoHolder => "no holder",
        }
    }
}

/// Result of resolving a stage role (243 D6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    /// The chosen owner (`Owner::Agent(name)` or `Owner::User`).
    pub holder: Owner,
    /// How `holder` was selected.
    pub reason: ResolveReason,
}

impl Resolution {
    /// `true` when no eligible role holder existed and resolution fell back to the manager.
    #[must_use]
    pub fn is_fallback(&self) -> bool {
        self.reason == ResolveReason::NoHolder
    }

    /// Event text matching design 243 D6/D13:
    /// - No holder: `no holder for role <role>`
    /// - Holder found: `<holder> (role <role>, <reason>)`
    #[must_use]
    pub fn event_detail(&self, role: &str) -> String {
        if self.reason == ResolveReason::NoHolder {
            return format!("no holder for role {role}");
        }
        let who = match &self.holder {
            Owner::Agent(a) => a.as_str(),
            Owner::User => "user",
            Owner::System => "system",
        };
        format!("{who} (role {role}, {})", self.reason.label())
    }
}

/// Extract the agent name from `created_by` (`"agent:<name>"`), or `None` for
/// `"user"`, `"user@<client>"`, or non-agent filers.
fn filer_agent(created_by: &str) -> Option<&str> {
    created_by
        .strip_prefix("agent:")
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Validate a filer's explicit `assign: { <role>: <assignee> }` at filing time (243 D6 step 1).
///
/// Refuses when `assignee` is not an agent (except `Owner::User` for reserved role `"user"`),
/// is unknown/unavailable on this engine, is paused, does not hold `role`, or is outside the
/// filer's reporting line (`in_line`).
pub fn validate_explicit_assign(
    role: &str,
    assignee: &Owner,
    created_by: &str,
    roster: &RosterSnapshot,
) -> Result<(), String> {
    if role == "user" {
        return match assignee {
            Owner::User => Ok(()),
            _ => Err("assign for role \"user\" must be user".into()),
        };
    }
    let Owner::Agent(name) = assignee else {
        return Err(format!("assign for role {role} must name an agent"));
    };
    let Some(agent) = roster.agents.get(name.as_str()) else {
        return Err(format!("assign {name} for role {role}: unknown agent"));
    };
    if !agent.available {
        return Err(format!(
            "assign {name} for role {role}: agent is not available on this engine"
        ));
    }
    if agent.paused {
        return Err(format!("assign {name} for role {role}: agent is paused"));
    }
    if !agent.roles.iter().any(|r| r == role) {
        return Err(format!(
            "assign {name} for role {role}: agent does not hold role {role}"
        ));
    }
    if let Some(filer) = filer_agent(created_by)
        && !roster.in_line(filer, name)
    {
        return Err(format!(
            "assign {name} for role {role}: agent is not in {filer}'s reporting line"
        ));
    }
    Ok(())
}

/// Resolve a stage's role to a holder following design 243 D6.
#[must_use]
pub fn resolve_role(req: &ResolveRequest<'_>) -> Resolution {
    // Reserved role `user` always goes directly to the user.
    if req.role == "user" {
        return Resolution {
            holder: Owner::User,
            reason: ResolveReason::ReservedUser,
        };
    }

    // Re-entry after send-back: keep the previous holder when still eligible.
    if let Some(Owner::Agent(prev)) = req.previous_holder
        && req
            .roster
            .agents
            .get(prev.as_str())
            .is_some_and(|a| a.is_eligible_for(req.role))
    {
        return Resolution {
            holder: Owner::Agent(prev.clone()),
            reason: ResolveReason::PreviousHolder,
        };
    }

    // Step 1: Explicit `assign`, if still eligible and in the filer's reporting line.
    if let Some(assignee) = req.explicit_assign
        && validate_explicit_assign(req.role, assignee, req.created_by, req.roster).is_ok()
    {
        return Resolution {
            holder: assignee.clone(),
            reason: ResolveReason::Explicit,
        };
    }

    // Step 2: Candidate rings.
    match filer_agent(req.created_by) {
        Some(filer) => {
            let mut anchor = Some(filer);
            let mut seen_anchors = BTreeSet::new();
            for _ in 0..MAX_LINE_DEPTH {
                let Some(cur) = anchor else {
                    break;
                };
                if !seen_anchors.insert(cur) {
                    break;
                }
                let candidates: Vec<&str> = req
                    .roster
                    .agents
                    .values()
                    .filter(|a| a.is_eligible_for(req.role) && req.roster.in_line(cur, &a.name))
                    .map(|a| a.name.as_str())
                    .collect();
                if !candidates.is_empty() {
                    return choose_candidate(&candidates, req.counts);
                }
                anchor = req.roster.manager_of(cur);
            }
        }
        None => {
            // User-filed (or non-agent) task searches the whole roster.
            let candidates: Vec<&str> = req
                .roster
                .agents
                .values()
                .filter(|a| a.is_eligible_for(req.role))
                .map(|a| a.name.as_str())
                .collect();
            if !candidates.is_empty() {
                return choose_candidate(&candidates, req.counts);
            }
        }
    }

    // Step 4: No holder → filer's manager (or `user` above root).
    Resolution {
        holder: req.roster.fallback_manager(req.created_by),
        reason: ResolveReason::NoHolder,
    }
}

/// Step 3: choose among a non-empty candidate ring.
/// Preference: warm in project > fewest open tasks > lexicographical name order.
fn choose_candidate(candidates: &[&str], counts: &TaskCounts) -> Resolution {
    debug_assert!(!candidates.is_empty());
    let mut ranked: Vec<(&str, bool, u32)> = candidates
        .iter()
        .map(|&name| {
            let warm = counts.warm_agents.contains(name);
            let load = counts.open_tasks.get(name).copied().unwrap_or(0);
            (name, warm, load)
        })
        .collect();
    ranked.sort_by(|a, b| (!a.1).cmp(&(!b.1)).then(a.2.cmp(&b.2)).then(a.0.cmp(b.0)));

    let (winner, winner_warm, winner_load) = ranked[0];
    let reason = if ranked.len() == 1 {
        ResolveReason::SoleCandidate
    } else {
        let same_warm_peers = ranked.iter().filter(|r| r.1 == winner_warm).count();
        if winner_warm && same_warm_peers == 1 {
            ResolveReason::WarmProject
        } else {
            let same_load_peers = ranked
                .iter()
                .filter(|r| r.1 == winner_warm && r.2 == winner_load)
                .count();
            if same_load_peers == 1 {
                ResolveReason::LeastLoaded
            } else {
                ResolveReason::NameOrder
            }
        }
    };
    Resolution {
        holder: Owner::Agent(winner.to_owned()),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Task, Wake};

    fn agent(name: &str, reports_to: Option<&str>, roles: &[&str]) -> AgentSnapshot {
        AgentSnapshot {
            name: name.to_owned(),
            reports_to: reports_to.map(str::to_owned),
            roles: roles.iter().map(|r| (*r).to_owned()).collect(),
            paused: false,
            available: true,
        }
    }

    fn roster(entries: impl IntoIterator<Item = AgentSnapshot>) -> RosterSnapshot {
        RosterSnapshot {
            agents: entries.into_iter().map(|a| (a.name.clone(), a)).collect(),
        }
    }

    /// Org tree used across resolver table tests:
    /// ```text
    /// user
    ///   └── theuth
    ///         ├── eng-lead
    ///         │     ├── dev-a
    ///         │     │     └── sub-a
    ///         │     ├── dev-b
    ///         │     └── rev-eng
    ///         └── ops-lead
    ///               └── rev-ops
    /// ```
    fn sample_roster() -> RosterSnapshot {
        roster([
            agent("theuth", None, &["coordinator"]),
            agent("eng-lead", Some("theuth"), &["lead"]),
            agent("dev-a", Some("eng-lead"), &["builder"]),
            agent("sub-a", Some("dev-a"), &["builder"]),
            agent("dev-b", Some("eng-lead"), &["builder", "reviewer"]),
            agent("rev-eng", Some("eng-lead"), &["reviewer"]),
            agent("ops-lead", Some("theuth"), &["lead"]),
            agent("rev-ops", Some("ops-lead"), &["reviewer"]),
        ])
    }

    #[test]
    fn explicit_assign_in_line_and_out_of_line() {
        let r = sample_roster();
        let counts = TaskCounts {
            open_tasks: BTreeMap::from([("rev-eng".into(), 10), ("dev-b".into(), 0)]),
            warm_agents: BTreeSet::from(["dev-b".into()]),
        };

        // In line: eng-lead assigns rev-eng (direct report) → accepted and beats warm/idle dev-b.
        let explicit = Owner::Agent("rev-eng".into());
        assert!(validate_explicit_assign("reviewer", &explicit, "agent:eng-lead", &r).is_ok());
        let res = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "agent:eng-lead",
            explicit_assign: Some(&explicit),
            previous_holder: None,
            roster: &r,
            counts: &counts,
        });
        assert_eq!(
            res,
            Resolution {
                holder: Owner::Agent("rev-eng".into()),
                reason: ResolveReason::Explicit,
            }
        );
        assert_eq!(
            res.event_detail("reviewer"),
            "rev-eng (role reviewer, explicit assign)"
        );

        // Out of line: eng-lead tries to assign rev-ops (under ops-lead) → refused at filing
        // and ignored at resolution time (falls through to eng-lead's subtree → dev-b).
        let out_of_line = Owner::Agent("rev-ops".into());
        let err =
            validate_explicit_assign("reviewer", &out_of_line, "agent:eng-lead", &r).unwrap_err();
        assert!(err.contains("reporting line"), "{err}");
        let res = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "agent:eng-lead",
            explicit_assign: Some(&out_of_line),
            previous_holder: None,
            roster: &r,
            counts: &counts,
        });
        assert_eq!(res.holder, Owner::Agent("dev-b".into()));
        assert_eq!(res.reason, ResolveReason::WarmProject);

        // User-filed explicit assign accepts any eligible agent in the roster.
        assert!(validate_explicit_assign("reviewer", &out_of_line, "user", &r).is_ok());
        let user_res = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "user",
            explicit_assign: Some(&out_of_line),
            previous_holder: None,
            roster: &r,
            counts: &counts,
        });
        assert_eq!(user_res.holder, Owner::Agent("rev-ops".into()));
        assert_eq!(user_res.reason, ResolveReason::Explicit);

        // Explicit assign missing role or paused is refused.
        let wrong_role = Owner::Agent("dev-a".into());
        assert!(
            validate_explicit_assign("reviewer", &wrong_role, "agent:eng-lead", &r)
                .unwrap_err()
                .contains("does not hold role")
        );
        let mut paused_r = r.clone();
        paused_r.agents.get_mut("rev-eng").unwrap().paused = true;
        assert!(
            validate_explicit_assign("reviewer", &explicit, "agent:eng-lead", &paused_r)
                .unwrap_err()
                .contains("paused")
        );
    }

    #[test]
    fn subtree_searched_before_managers_subtree_and_root() {
        let r = sample_roster();
        // Make dev-b (in eng-lead's subtree) warm and idle, while sub-a (in dev-a's subtree)
        // is heavily loaded and cold. dev-a's own subtree must still win!
        let counts = TaskCounts {
            open_tasks: BTreeMap::from([
                ("dev-a".into(), 5),
                ("sub-a".into(), 4),
                ("dev-b".into(), 0),
            ]),
            warm_agents: BTreeSet::from(["dev-b".into()]),
        };
        let res = resolve_role(&ResolveRequest {
            role: "builder",
            created_by: "agent:dev-a",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &counts,
        });
        // Ring 0 for dev-a is {dev-a (load 5), sub-a (load 4)} → sub-a wins over dev-a;
        // dev-b is in ring 1 and is not considered.
        assert_eq!(res.holder, Owner::Agent("sub-a".into()));
        assert_eq!(res.reason, ResolveReason::LeastLoaded);

        // For `reviewer` filed by dev-a: ring 0 ({dev-a, sub-a}) has none, so ring 1
        // (eng-lead's subtree: {dev-b, rev-eng}) wins; ring 2 (rev-ops) is not considered
        // even if rev-ops is warm and idle.
        let counts2 = TaskCounts {
            open_tasks: BTreeMap::from([
                ("dev-b".into(), 3),
                ("rev-eng".into(), 2),
                ("rev-ops".into(), 0),
            ]),
            warm_agents: BTreeSet::from(["rev-ops".into()]),
        };
        let res2 = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "agent:dev-a",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &counts2,
        });
        assert_eq!(res2.holder, Owner::Agent("rev-eng".into()));
        assert_eq!(res2.reason, ResolveReason::LeastLoaded);

        // When eng-lead's subtree has no eligible `coordinator`, walking up reaches theuth (ring 2).
        let res3 = resolve_role(&ResolveRequest {
            role: "coordinator",
            created_by: "agent:dev-a",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &TaskCounts::default(),
        });
        assert_eq!(res3.holder, Owner::Agent("theuth".into()));
        assert_eq!(res3.reason, ResolveReason::SoleCandidate);
    }

    #[test]
    fn paused_and_unavailable_agents_are_excluded() {
        let mut r = sample_roster();
        r.agents.get_mut("dev-b").unwrap().paused = true;
        r.agents.get_mut("rev-eng").unwrap().available = false;

        // With both eng-lead reviewers excluded, ring 1 is empty and ring 2 (theuth's subtree)
        // finds rev-ops!
        let res = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "agent:eng-lead",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &TaskCounts::default(),
        });
        assert_eq!(res.holder, Owner::Agent("rev-ops".into()));
        assert_eq!(res.reason, ResolveReason::SoleCandidate);
    }

    #[test]
    fn warm_project_then_least_loaded_then_name_order() {
        let r = roster([
            agent("theuth", None, &[]),
            agent("eng-lead", Some("theuth"), &[]),
            agent("rv-c", Some("eng-lead"), &["reviewer"]),
            agent("rv-b", Some("eng-lead"), &["reviewer"]),
            agent("rv-a", Some("eng-lead"), &["reviewer"]),
        ]);

        // 1. Warm project beats lower open task count.
        let counts_warm = TaskCounts {
            open_tasks: BTreeMap::from([("rv-c".into(), 5), ("rv-a".into(), 0)]),
            warm_agents: BTreeSet::from(["rv-c".into()]),
        };
        let res_warm = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "agent:eng-lead",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &counts_warm,
        });
        assert_eq!(res_warm.holder, Owner::Agent("rv-c".into()));
        assert_eq!(res_warm.reason, ResolveReason::WarmProject);

        // 2. Two warm agents → least loaded wins among the warm ones.
        let counts_warm_load = TaskCounts {
            open_tasks: BTreeMap::from([
                ("rv-c".into(), 1),
                ("rv-b".into(), 3),
                ("rv-a".into(), 0),
            ]),
            warm_agents: BTreeSet::from(["rv-b".into(), "rv-c".into()]),
        };
        let res_warm_load = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "agent:eng-lead",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &counts_warm_load,
        });
        assert_eq!(res_warm_load.holder, Owner::Agent("rv-c".into()));
        assert_eq!(res_warm_load.reason, ResolveReason::LeastLoaded);
        assert_eq!(
            res_warm_load.event_detail("reviewer"),
            "rv-c (role reviewer, least loaded)"
        );

        // 3. No warm agents, tied on load → lexicographical name order wins.
        let counts_tie = TaskCounts {
            open_tasks: BTreeMap::from([
                ("rv-a".into(), 2),
                ("rv-b".into(), 2),
                ("rv-c".into(), 2),
            ]),
            warm_agents: BTreeSet::new(),
        };
        let res_tie = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "agent:eng-lead",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &counts_tie,
        });
        assert_eq!(res_tie.holder, Owner::Agent("rv-a".into()));
        assert_eq!(res_tie.reason, ResolveReason::NameOrder);
    }

    #[test]
    fn no_holder_falls_back_to_filers_manager_or_user_above_root() {
        let r = sample_roster();

        // dev-a's manager is eng-lead.
        let res_dev = resolve_role(&ResolveRequest {
            role: "releaser",
            created_by: "agent:dev-a",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &TaskCounts::default(),
        });
        assert_eq!(res_dev.holder, Owner::Agent("eng-lead".into()));
        assert_eq!(res_dev.reason, ResolveReason::NoHolder);
        assert!(res_dev.is_fallback());
        assert_eq!(
            res_dev.event_detail("releaser"),
            "no holder for role releaser"
        );

        // eng-lead's manager is theuth.
        let res_lead = resolve_role(&ResolveRequest {
            role: "releaser",
            created_by: "agent:eng-lead",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &TaskCounts::default(),
        });
        assert_eq!(res_lead.holder, Owner::Agent("theuth".into()));
        assert!(res_lead.is_fallback());

        // theuth's manager is user.
        let res_root = resolve_role(&ResolveRequest {
            role: "releaser",
            created_by: "agent:theuth",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &TaskCounts::default(),
        });
        assert_eq!(res_root.holder, Owner::User);
        assert!(res_root.is_fallback());

        // user-filed with no holder falls back to user.
        let res_user = resolve_role(&ResolveRequest {
            role: "releaser",
            created_by: "user@desktop",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &TaskCounts::default(),
        });
        assert_eq!(res_user.holder, Owner::User);
        assert!(res_user.is_fallback());
    }

    #[test]
    fn user_filed_searches_entire_roster_and_reserved_user_role() {
        let r = sample_roster();
        let counts = TaskCounts {
            open_tasks: BTreeMap::from([
                ("dev-b".into(), 3),
                ("rev-eng".into(), 2),
                ("rev-ops".into(), 0),
            ]),
            warm_agents: BTreeSet::new(),
        };
        // Across the entire roster, rev-ops has fewest open tasks.
        let res = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "user",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &counts,
        });
        assert_eq!(res.holder, Owner::Agent("rev-ops".into()));
        assert_eq!(res.reason, ResolveReason::LeastLoaded);

        // Reserved role `user` always returns Owner::User.
        let user_stage = resolve_role(&ResolveRequest {
            role: "user",
            created_by: "agent:eng-lead",
            explicit_assign: None,
            previous_holder: None,
            roster: &r,
            counts: &counts,
        });
        assert_eq!(user_stage.holder, Owner::User);
        assert_eq!(user_stage.reason, ResolveReason::ReservedUser);
        assert!(!user_stage.is_fallback());
    }

    #[test]
    fn previous_holder_kept_on_reentry_when_eligible_else_reresolved() {
        let mut r = sample_roster();
        let prev = Owner::Agent("rev-eng".into());
        let counts = TaskCounts {
            open_tasks: BTreeMap::from([("rev-eng".into(), 10), ("dev-b".into(), 0)]),
            warm_agents: BTreeSet::from(["dev-b".into()]),
        };

        // Still eligible → stays with rev-eng despite dev-b being warm and idle.
        let kept = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "agent:eng-lead",
            explicit_assign: None,
            previous_holder: Some(&prev),
            roster: &r,
            counts: &counts,
        });
        assert_eq!(kept.holder, Owner::Agent("rev-eng".into()));
        assert_eq!(kept.reason, ResolveReason::PreviousHolder);

        // Once rev-eng is paused, re-entry resolves to dev-b.
        r.agents.get_mut("rev-eng").unwrap().paused = true;
        let rerouted = resolve_role(&ResolveRequest {
            role: "reviewer",
            created_by: "agent:eng-lead",
            explicit_assign: None,
            previous_holder: Some(&prev),
            roster: &r,
            counts: &counts,
        });
        assert_eq!(rerouted.holder, Owner::Agent("dev-b".into()));
        assert_eq!(rerouted.reason, ResolveReason::SoleCandidate);
    }

    #[test]
    fn cyclic_reports_to_does_not_loop_and_snapshot_reads_router() {
        let cyclic = roster([agent("a", Some("b"), &[]), agent("b", Some("a"), &[])]);
        assert!(!cyclic.in_line("c", "a"));
        let res = resolve_role(&ResolveRequest {
            role: "builder",
            created_by: "agent:a",
            explicit_assign: None,
            previous_holder: None,
            roster: &cyclic,
            counts: &TaskCounts::default(),
        });
        assert_eq!(res.holder, Owner::Agent("b".into()));
        assert!(res.is_fallback());

        struct StubRouter;
        #[async_trait::async_trait]
        impl DeskRouter for StubRouter {
            fn desk_for(&self, _: &str) -> Option<String> {
                None
            }
            async fn deliver(&self, _: &str, _: &Wake, _: Option<&Task>) -> anyhow::Result<()> {
                Ok(())
            }
            fn manager_of(&self, agent: &str) -> Option<String> {
                (agent == "dev").then(|| "theuth".into())
            }
            fn agents(&self) -> Vec<String> {
                vec!["dev".into(), "theuth".into()]
            }
            fn roles_of(&self, agent: &str) -> Vec<String> {
                match agent {
                    "dev" => vec!["builder".into()],
                    "theuth" => vec!["reviewer".into()],
                    _ => Vec::new(),
                }
            }
        }

        let snap = RosterSnapshot::from_router(&StubRouter);
        assert_eq!(snap.agents["dev"].roles, vec!["builder"]);
        assert_eq!(snap.agents["dev"].reports_to.as_deref(), Some("theuth"));
        assert_eq!(snap.agents["theuth"].roles, vec!["reviewer"]);
        assert_eq!(snap.agents["theuth"].reports_to, None);
    }
}
