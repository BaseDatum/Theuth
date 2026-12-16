//! 243 (C) Execution-graph ledger methods: stage entry, transition evaluation,
//! verdict/done/returned/route handlers, action completion & restart recovery,
//! and D9 guardrails. Included as a child module of [`crate::ledger`].

use std::collections::BTreeMap;
use std::path::Path;

use super::*;
use crate::graph::builtins::parse_builtin;
use crate::graph::engine::{
    PrevStage, STAGE_END, STAGE_MANAGER, TransitionInput, TransitionOutcome, check_requires,
    evaluate_transitions, next_verdict_stage, render_stage_block, resolve_params,
};
use crate::graph::file::{
    ActionCwd, FREEFORM, GraphSpec, Predicate, ROLE_USER, StageAction, StageSpec, TARGET_END,
    TARGET_MANAGER, TreeSpec, parse_and_validate, validate_name,
};
use crate::graph::resolve::{
    ResolveReason, ResolveRequest, RosterSnapshot, resolve_role, validate_explicit_assign,
};
use crate::graph::runner::{ActionResult, PendingAction};
use crate::graph::store::GraphStore;
use crate::graph::{ResolveGraphForFiling, ResolvedGraph};
use crate::types::{StageTree, StageVerdict, UserDecision};

/// Seven days in milliseconds (243 D6 step 3 warm-project window).
const WARM_PROJECT_WINDOW_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Prefix of decision packets created for `role: user` stages with `approve`/`refuse` predicates.
pub(crate) const STAGE_DECISION_PREFIX: &str = "decision:stage:";

impl Ledger {
    /// Drain mechanical actions queued by recent graph transitions (243 D11).
    pub fn take_pending_actions(&self) -> Vec<PendingAction> {
        std::mem::take(
            &mut *self
                .pending_actions
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }

    /// Drain stage trees queued for automatic cleanup after `end` or `cancelled` (243 D11).
    pub fn take_pending_cleanups(&self) -> Vec<StageTree> {
        std::mem::take(
            &mut *self
                .pending_cleanups
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }

    pub(crate) fn queue_action(&self, action: PendingAction) {
        self.pending_actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(action);
    }

    pub(crate) fn queue_cleanup(&self, tree: StageTree) {
        self.pending_cleanups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tree);
    }

    /// Resolve a graph name for a **new** task filing (or `task_route` graph switch).
    ///
    /// Uses the live [`crate::graph::Graphs`] actor when running (so broken files on disk are
    /// refused per D2); falls back to `graph_versions` + built-ins in standalone ledger tests.
    pub(crate) async fn resolve_graph_for_filing(&self, raw: &str) -> R<ResolvedGraph> {
        let name = raw.trim();
        if name.is_empty() || name == FREEFORM {
            let spec = parse_builtin(FREEFORM).expect("freeform parses");
            return Ok(ResolvedGraph {
                pin: FREEFORM.to_owned(),
                spec,
                version: None,
            });
        }
        // Allow explicit `<name>@<version>` pins if passed directly.
        if name.contains('@') {
            return self.resolve_pinned_graph(name).await;
        }
        if let Some(graphs) = crate::graph::actor() {
            return graphs
                .ask(ResolveGraphForFiling {
                    name: name.to_owned(),
                })
                .await
                .map_err(|e| match e {
                    kameo::error::SendError::HandlerError(msg) => msg,
                    other => format!("graphs actor unavailable: {other}"),
                });
        }
        validate_name(name)?;
        let gstore = GraphStore::new(self.store.clone());
        if let Some(latest) = gstore.latest_version(name).await.map_err(db)? {
            let spec = parse_and_validate(name, &latest.text)?;
            return Ok(ResolvedGraph {
                pin: GraphStore::version_id(name, latest.version),
                spec,
                version: Some(latest.version),
            });
        }
        if let Some(spec) = parse_builtin(name) {
            return Ok(ResolvedGraph {
                pin: GraphStore::version_id(name, 0),
                spec,
                version: Some(0),
            });
        }
        Err(format!("unknown graph '{name}'"))
    }

    /// Resolve an already-pinned `<name>@<version>` from replicated `graph_versions` or built-ins.
    /// Returns `Err` if a mesh peer lacks the pinned `graph_versions` row (243 §3 Mesh check).
    pub async fn resolve_pinned_graph(&self, pin: &str) -> R<ResolvedGraph> {
        if pin == FREEFORM {
            let spec = parse_builtin(FREEFORM).expect("freeform parses");
            return Ok(ResolvedGraph {
                pin: FREEFORM.to_owned(),
                spec,
                version: None,
            });
        }
        let Some((name, ver_str)) = pin.split_once('@') else {
            return Err(format!(
                "invalid graph pin {pin:?}: expected '<name>@<version>'"
            ));
        };
        validate_name(name)?;
        let version: u32 = ver_str
            .parse()
            .map_err(|_| format!("invalid graph pin {pin:?}: bad version {ver_str:?}"))?;
        if version == 0 {
            let spec = parse_builtin(name)
                .ok_or_else(|| format!("graph pin '{pin}' references unknown built-in '{name}'"))?;
            return Ok(ResolvedGraph {
                pin: pin.to_owned(),
                spec,
                version: Some(0),
            });
        }
        let gstore = GraphStore::new(self.store.clone());
        let row = gstore
            .get_version(name, version)
            .await
            .map_err(db)?
            .ok_or_else(|| format!("graph version '{pin}' not found"))?;
        let spec = parse_and_validate(name, &row.text)?;
        Ok(ResolvedGraph {
            pin: pin.to_owned(),
            spec,
            version: Some(version),
        })
    }

    /// Validate explicit role assignments (`assign: { role: owner }`) against `spec` and the
    /// current roster using D6 [`validate_explicit_assign`] (243 D6, D7).
    pub(crate) fn validate_graph_assign(
        &self,
        spec: &GraphSpec,
        provided_assign: &BTreeMap<String, Owner>,
        actor: &str,
    ) -> R<()> {
        if provided_assign.is_empty() {
            return Ok(());
        }
        let declared_roles: std::collections::HashSet<&str> = spec
            .stages
            .iter()
            .filter_map(|s| s.role.as_deref())
            .collect();
        let snap = self
            .router
            .as_deref()
            .map(RosterSnapshot::from_router)
            .unwrap_or_default();
        for (role, owner) in provided_assign {
            if !declared_roles.contains(role.as_str()) {
                return Err(format!(
                    "graph '{}': assign names unknown role '{role}'",
                    spec.name
                ));
            }
            validate_explicit_assign(role, owner, actor, &snap)?;
        }
        Ok(())
    }

    /// Validate `graph`, `params`, `requires`, and `assign` for a new graph task (243 D6, D7).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn prepare_graph_filing(
        &self,
        raw_graph: Option<&str>,
        provided_params: &BTreeMap<String, String>,
        provided_assign: &BTreeMap<String, Owner>,
        done_when: Option<&str>,
        external: &[String],
        attachments: &[agent::attach::AttachRef],
        created_by: &str,
    ) -> R<Option<(ResolvedGraph, BTreeMap<String, String>)>> {
        let Some(raw) = raw_graph.map(str::trim).filter(|s| !s.is_empty()) else {
            if !provided_params.is_empty() {
                return Err("cannot set params on a freeform task; specify a graph".into());
            }
            if !provided_assign.is_empty() {
                return Err("cannot set assign on a freeform task; specify a graph".into());
            }
            return Ok(None);
        };
        if raw == FREEFORM {
            if !provided_params.is_empty() {
                return Err("cannot set params on a freeform task; specify a graph".into());
            }
            if !provided_assign.is_empty() {
                return Err("cannot set assign on a freeform task; specify a graph".into());
            }
            return Ok(None);
        }
        let resolved = self.resolve_graph_for_filing(raw).await?;
        if resolved.pin == FREEFORM {
            if !provided_params.is_empty() {
                return Err("cannot set params on a freeform task; specify a graph".into());
            }
            if !provided_assign.is_empty() {
                return Err("cannot set assign on a freeform task; specify a graph".into());
            }
            return Ok(None);
        }
        let params = resolve_params(&resolved.spec, provided_params)?;
        check_requires(&resolved.spec, done_when, external, attachments)?;
        self.validate_graph_assign(&resolved.spec, provided_assign, created_by)?;
        Ok(Some((resolved, params)))
    }

    /// 243 D9: guard raw state transitions (`task_move` / `task_update`) on a graph task so
    /// non-user agents cannot skip the graph's transitions. Freeform tasks and user/system actors
    /// pass straight through unchanged. Root `theuth` desk acting on the owner's explicit request
    /// may also close directly to `done` from `doing`/`todo`/`blocked`/`review`.
    pub(crate) async fn guard_graph_transition(
        &self,
        t: &Task,
        to: TaskState,
        actor: &str,
        session: Option<&str>,
        _blockers: &[String],
    ) -> R<()> {
        if t.graph.is_none() || to == t.state || is_user(actor) || actor == "system" {
            return Ok(());
        }
        if to == TaskState::Done
            && matches!(
                t.state,
                TaskState::Doing | TaskState::Todo | TaskState::Blocked | TaskState::Review
            )
            && self.is_root_theuth_desk(actor, session)
        {
            return Ok(());
        }
        match (t.state, to) {
            (_, TaskState::Cancelled) => Ok(()),
            // D8: `backlog → todo` starts the graph at `start`.
            (TaskState::Backlog, TaskState::Todo) => Ok(()),
            // D9: `blocked{on}` / `delegated{to}` stay in the current stage.
            (TaskState::Doing | TaskState::Todo, TaskState::Blocked) => Ok(()),
            // Resuming a blocked task stays in its current stage (Self::guard checks empty blockers).
            (TaskState::Blocked, TaskState::Todo | TaskState::Doing) => Ok(()),
            // D9: naming a reviewer / moving directly to `review` is an off-graph arrow.
            (_, TaskState::Review) => Err(self.refuse_graph_review_disposition(&t.id).await),
            // Every other state move skips the graph's transitions.
            _ => Err(self.refuse_off_graph_move(t, to).await),
        }
    }

    /// 243 D9: clear refusal text when a non-user agent attempts an off-graph state move.
    pub(crate) async fn refuse_off_graph_move(&self, t: &Task, to: TaskState) -> String {
        let pin = t.graph.as_deref().unwrap_or("graph");
        let from = t.state.as_str();
        let to_s = to.as_str();
        if t.state == TaskState::Backlog && t.stage.is_none() {
            let start_hint = self
                .resolve_pinned_graph(pin)
                .await
                .ok()
                .and_then(|r| r.spec.start)
                .map(|s| format!(" to enter stage '{s}'"))
                .unwrap_or_default();
            return format!(
                "this task runs graph {pin} (backlog); start it with state: todo{start_hint} (cannot move directly to {to_s})"
            );
        }
        let Some(stage_id) = t.stage.as_deref() else {
            return format!(
                "this task runs graph {pin}; direct move {from} → {to_s} skips the graph's transitions — send it back to your manager (disposition returned)"
            );
        };
        if stage_id == STAGE_MANAGER {
            return format!(
                "this task runs graph {pin} at {STAGE_MANAGER}; call task_route to re-enter a stage or disposition returned to escalate to your manager (direct move {from} → {to_s} is off-graph)"
            );
        }
        if let Ok(resolved) = self.resolve_pinned_graph(pin).await
            && let Some(st) = resolved.spec.stage(stage_id)
        {
            if st.action.is_some() {
                return format!(
                    "this task runs graph {pin} (stage '{stage_id}' is an automated action stage run by the engine); direct move {from} → {to_s} is off-graph — send it back to your manager (disposition returned)"
                );
            }
            if st.verdict {
                return format!(
                    "this task runs graph {pin} (stage '{stage_id}'); submit verdict accept or send_back (or task_move review → done/todo), or send it back to your manager (disposition returned) — direct move {from} → {to_s} skips the graph's transitions"
                );
            }
            return format!(
                "this task runs graph {pin} (stage '{stage_id}'); finish the stage with disposition done (the graph handles transitions; only 'end' closes the task) or send it back to your manager (disposition returned) — direct move {from} → {to_s} skips the graph's transitions"
            );
        }
        format!(
            "this task runs graph {pin} (stage '{stage_id}'); direct move {from} → {to_s} skips the graph's transitions — send it back to your manager (disposition returned)"
        )
    }

    /// 243 D9: refusal text when a non-user agent tries to patch `owner` or `reviewer` directly
    /// on a started graph task via `task_update`.
    pub(crate) fn refuse_graph_owner_or_reviewer_patch(&self, t: &Task) -> String {
        let pin = t.graph.as_deref().unwrap_or("graph");
        format!(
            "this task runs graph {pin}; reassign within the current stage's role using task_reassign, or send it back to your manager (disposition returned)"
        )
    }

    /// Raise a wake carrying an optional `body` (e.g. D10 `<stage>` block) and log the wake event.
    pub(crate) async fn wake_with_body(
        &self,
        t: &Task,
        who: &Owner,
        reason: WakeReason,
        body: Option<&str>,
        actor: &str,
    ) {
        let Some(agent) = agent_name(who) else { return };
        if Self::is_retry_capped(t)
            && !matches!(
                reason,
                WakeReason::Comment | WakeReason::Mention | WakeReason::Answer
            )
        {
            tracing::debug!(
                agent,
                task = %t.id,
                reason = reason.as_str(),
                "wake not raised: task parked on retry cap"
            );
            return;
        }
        if !reason.applies_to(t.state) {
            tracing::debug!(
                agent,
                task = %t.id,
                reason = reason.as_str(),
                state = t.state.as_str(),
                "wake not raised: stale"
            );
            return;
        }
        if let Err(e) = self
            .store
            .raise_with_body(agent, Some(&t.id), reason, None, body, self.now())
            .await
        {
            tracing::error!(agent, "wake not raised: {e:#}");
            return;
        }
        let e = TaskEvent {
            at_ms: self.now(),
            actor: actor.to_owned(),
            session: None,
            field: "wake".to_owned(),
            before: None,
            after: Some(agent.to_owned()),
        };
        let line = if self.paused(agent) {
            format!(
                "- {} **{actor}** queued for {agent} (paused) ({})",
                stamp(e.at_ms),
                reason.as_str()
            )
        } else {
            format!(
                "- {} **{actor}** woke {agent} ({})",
                stamp(e.at_ms),
                reason.as_str()
            )
        };
        self.record(t, &e, &line).await;
    }

    /// Count how many times `stage_id` has been entered for `id` (for D4 `round_below: N`).
    async fn stage_entry_count(&self, id: &TaskId, stage_id: &str) -> R<u32> {
        let events = self.store.events(id).await.map_err(db)?;
        let count = events
            .iter()
            .filter(|e| e.field == "stage" && e.after.as_deref() == Some(stage_id))
            .count();
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    /// Find the most recent resolved holder of `stage_id` from `task_events` (for D6 re-entry).
    async fn previous_holder_for_stage(&self, id: &TaskId, stage_id: &str) -> R<Option<Owner>> {
        let events = self.store.events(id).await.map_err(db)?;
        let mut cur_stage: Option<&str> = None;
        let mut last_holder: Option<Owner> = None;
        for e in &events {
            if e.field == "stage" {
                cur_stage = e.after.as_deref();
            } else if e.field == "holder"
                && cur_stage == Some(stage_id)
                && let Some(detail) = e.after.as_deref()
                && !detail.starts_with("no holder for role ")
                && let Some((who, _)) = detail.split_once(" (role ")
            {
                let parsed = if who == "user" {
                    Owner::User
                } else if who == "system" {
                    Owner::System
                } else {
                    Owner::Agent(who.to_owned())
                };
                last_holder = Some(parsed);
            }
        }
        Ok(last_holder)
    }

    /// `true` when the task's stage/review packet lists checks and every check has `done: true` (D4).
    async fn stage_checks_done(&self, id: &TaskId) -> R<bool> {
        let Some(pkt) = self
            .store
            .packet(&packet::review_key(id))
            .await
            .map_err(db)?
        else {
            return Ok(false);
        };
        Ok(!pkt.checks.is_empty() && pkt.checks.iter().all(|c| c.done))
    }

    /// Who holds the current stage of a graph task: `reviewer` on verdict stages, else `owner`.
    pub(crate) fn current_stage_holder(t: &Task, stage: Option<&StageSpec>) -> Owner {
        if stage.is_some_and(|s| s.verdict) {
            t.reviewer.clone().unwrap_or_else(|| t.owner.clone())
        } else {
            t.owner.clone()
        }
    }

    /// Resolve manager to escalate to from `t` (actor's manager if agent, else stage holder's
    /// manager, else filer's manager / user).
    fn resolve_escalation_manager(&self, t: &Task, holder: &Owner, actor: &str) -> Owner {
        if let Some(a) = actor.strip_prefix("agent:") {
            return self.manager_of(a);
        }
        if let Owner::Agent(a) = holder {
            return self.manager_of(a);
        }
        if let Owner::Agent(a) = &t.owner {
            return self.manager_of(a);
        }
        if let Some(filer) = t.created_by.strip_prefix("agent:") {
            return self.manager_of(filer);
        }
        Owner::User
    }

    /// Enter `target` (`<stage>`, `"end"`, `"manager"`, or `"user"`) on graph task `t` (D6, D8,
    /// D10, D11, D12, D13).
    ///
    /// Returns `Some(before)` when `t` transitioned out of `Doing` (so `&mut self` callers can
    /// invoke `note_left_doing`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn enter_stage(
        &self,
        t: &mut Task,
        spec: &GraphSpec,
        target: &str,
        prev: Option<&PrevStage>,
        round: Option<(u32, u32)>,
        actor: &str,
        session: Option<&str>,
    ) -> R<Option<Task>> {
        let before = t.clone();
        let before_stage_spec = before.stage.as_deref().and_then(|s| spec.stage(s));
        let before_holder = Self::current_stage_holder(&before, before_stage_spec);

        // Reserved target: `end` (D1, D8, D11).
        if target == TARGET_END {
            t.stage = Some(STAGE_END.to_owned());
            t.state = TaskState::Done;
            t.checkout = None;
            t.updated_ms = self.now();
            self.save(t).await?;
            self.invalidate_cost_owner(&before.owner);
            self.event(
                t,
                "system",
                session,
                "stage",
                before.stage.clone(),
                t.stage.clone(),
            )
            .await;
            if t.state != before.state {
                self.event(
                    t,
                    "system",
                    session,
                    "state",
                    Some(before.state.as_str().into()),
                    Some("done".into()),
                )
                .await;
            }
            self.say(t, "system", "done because: criteria met").await;
            if let Some(ref iid) = t.item {
                self.reconcile_item_state(iid, "system").await?;
            }
            self.on_closed(t).await?;
            if spec.cleanup
                && let Some(tree) = &t.tree
            {
                self.queue_cleanup(tree.clone());
            }
            return Ok((before.state == TaskState::Doing).then_some(before));
        }

        // Reserved target: `manager` or `user` (D5 `over: user`, D8, D9).
        if target == TARGET_MANAGER || target == ROLE_USER {
            let mgr = if target == ROLE_USER {
                Owner::User
            } else {
                self.resolve_escalation_manager(&before, &before_holder, actor)
            };
            t.stage = Some(STAGE_MANAGER.to_owned());
            t.owner = mgr.clone();
            t.checkout = None;
            t.state = if self.any_open(&t.blockers).await? {
                TaskState::Blocked
            } else {
                TaskState::Todo
            };
            t.updated_ms = self.now();
            self.save(t).await?;
            if before.owner != t.owner {
                self.event(
                    t,
                    actor,
                    session,
                    "owner",
                    Some(before.owner.to_string()),
                    Some(t.owner.to_string()),
                )
                .await;
            }
            self.event(
                t,
                actor,
                session,
                "stage",
                before.stage.clone(),
                t.stage.clone(),
            )
            .await;
            if t.state != before.state {
                self.event(
                    t,
                    actor,
                    session,
                    "state",
                    Some(before.state.as_str().into()),
                    Some(t.state.as_str().into()),
                )
                .await;
                if let Some(ref iid) = t.item {
                    self.reconcile_item_state(iid, actor).await?;
                }
            }
            if t.state != TaskState::Blocked {
                self.wake_with_body(t, &t.owner, WakeReason::Reassigned, None, actor)
                    .await;
            }
            return Ok((before.state == TaskState::Doing).then_some(before));
        }

        let stage = spec
            .stage(target)
            .ok_or_else(|| format!("graph '{}': unknown stage '{target}'", spec.name))?;

        // D12 Tree continuity check & engine pinning.
        let needs_tree = matches!(stage.tree, Some(TreeSpec::SameAs { .. }))
            || matches!(
                stage.action,
                Some(StageAction::Run {
                    cwd: Some(ActionCwd::Tree),
                    ..
                })
            );
        if needs_tree {
            match t.tree.clone() {
                None => {
                    let msg = format!("tree gone: stage '{}' requires a tree", stage.id);
                    self.say(t, "system", &msg).await;
                    let p = PrevStage {
                        stage: stage.id.clone(),
                        note: Some(msg),
                        output: None,
                    };
                    return Box::pin(self.enter_stage(
                        t,
                        spec,
                        TARGET_MANAGER,
                        Some(&p),
                        None,
                        "system",
                        session,
                    ))
                    .await;
                }
                Some(tree) => {
                    t.where_ = Some(tree.engine.clone());
                    let check_local = tree.engine == self.engine || tree.engine.is_empty();
                    if check_local && !Path::new(&tree.path).exists() {
                        let msg = format!("tree gone: {}", tree.path);
                        self.say(t, "system", &msg).await;
                        let p = PrevStage {
                            stage: stage.id.clone(),
                            note: Some(msg),
                            output: None,
                        };
                        return Box::pin(self.enter_stage(
                            t,
                            spec,
                            TARGET_MANAGER,
                            Some(&p),
                            None,
                            "system",
                            session,
                        ))
                        .await;
                    }
                }
            }
        }

        // Mechanical action stage (D8, D11).
        if let Some(action) = &stage.action {
            t.stage = Some(stage.id.clone());
            t.checkout = None;
            t.state = if self.any_open(&t.blockers).await? {
                TaskState::Blocked
            } else {
                TaskState::Doing
            };
            t.updated_ms = self.now();
            self.save(t).await?;
            self.event(
                t,
                actor,
                session,
                "stage",
                before.stage.clone(),
                t.stage.clone(),
            )
            .await;
            if t.where_ != before.where_ {
                self.event(
                    t,
                    actor,
                    session,
                    "where",
                    before.where_.clone(),
                    t.where_.clone(),
                )
                .await;
            }
            if t.state != before.state {
                self.event(
                    t,
                    actor,
                    session,
                    "state",
                    Some(before.state.as_str().into()),
                    Some(t.state.as_str().into()),
                )
                .await;
                if let Some(ref iid) = t.item {
                    self.reconcile_item_state(iid, actor).await?;
                }
            }
            if t.state == TaskState::Doing && self.works(t) {
                self.queue_action(PendingAction {
                    task_id: t.id.clone(),
                    stage_id: stage.id.clone(),
                    action: action.clone(),
                    params: t.params.clone(),
                    tree: t.tree.clone(),
                    lock: spec.lock.clone(),
                });
            }
            return Ok((before.state == TaskState::Doing).then_some(before));
        }

        // Role stage (D6, D8, D10, D13).
        let role = stage
            .role
            .as_deref()
            .ok_or_else(|| format!("stage '{}': missing role and action", stage.id))?;
        let roster = self
            .router
            .as_deref()
            .map(RosterSnapshot::from_router)
            .unwrap_or_default();
        let warm_since = self.now().saturating_sub(WARM_PROJECT_WINDOW_MS);
        let counts = self
            .store
            .task_counts(t.project.as_deref(), warm_since)
            .await
            .unwrap_or_default();
        let prev_holder = self.previous_holder_for_stage(&t.id, &stage.id).await?;
        let resolution = resolve_role(&ResolveRequest {
            role,
            created_by: &t.created_by,
            explicit_assign: t.assign.get(role),
            previous_holder: prev_holder.as_ref(),
            roster: &roster,
            counts: &counts,
        });

        // D8 state / owner / reviewer derivation.
        if role == ROLE_USER {
            if stage.verdict {
                t.reviewer = Some(Owner::User);
                t.state = TaskState::Review;
            } else {
                t.owner = Owner::User;
                t.state = TaskState::Todo;
            }
        } else if stage.verdict {
            // owner unchanged (the last doer); reviewer = holder; state = review
            t.reviewer = Some(resolution.holder.clone());
            t.state = TaskState::Review;
        } else {
            // owner = holder; reviewer = next verdict stage's holder if resolved, else unchanged
            t.owner = resolution.holder.clone();
            if let Some(next_v) = next_verdict_stage(spec, stage)
                && let Some(vr) = next_v.role.as_deref()
            {
                let next_res = resolve_role(&ResolveRequest {
                    role: vr,
                    created_by: &t.created_by,
                    explicit_assign: t.assign.get(vr),
                    previous_holder: None,
                    roster: &roster,
                    counts: &counts,
                });
                if !next_res.is_fallback() {
                    t.reviewer = Some(next_res.holder);
                }
            }
            t.state = TaskState::Todo;
        }

        // D4 `approve` / `refuse` on `role: user`: open a decision packet for the stage.
        if role == ROLE_USER
            && stage.next.iter().any(|tr| {
                tr.when
                    .iter()
                    .any(|p| matches!(p, Predicate::Approve | Predicate::Refuse))
            })
        {
            let key = stage_decision_key(&t.id, &stage.id);
            let summary = stage
                .brief
                .as_deref()
                .map(|b| crate::graph::engine::render_brief(b, t, &Owner::User, prev, round))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "Stage `{}` on task {} ({}) awaiting user approval (approve / refuse).",
                        stage.id,
                        short(&t.id),
                        t.title
                    )
                });
            let pkt = packet::Packet {
                key,
                kind: packet::PacketKind::Decision,
                task: t.id.clone(),
                by: "system".to_owned(),
                at_ms: self.now(),
                question: Some(summary.clone()),
                summary,
                board: None,
                options: vec![
                    packet::PacketOption {
                        label: "Approve".into(),
                        description: Some("Proceed via approve transition".into()),
                    },
                    packet::PacketOption {
                        label: "Refuse".into(),
                        description: Some("Follow refuse transition".into()),
                    },
                ],
                recommended: Some(0),
                pointers: Vec::new(),
                checks: Vec::new(),
                recommendation: None,
                items: Vec::new(),
                to: Some("user".to_owned()),
                if_wrong: None,
                if_yes: None,
                if_no: None,
                left_to_agent_ms: None,
            };
            let _ = self.store.put_packet(&pkt).await;
        }

        if self.any_open(&t.blockers).await? {
            t.state = TaskState::Blocked;
        }
        t.stage = Some(stage.id.clone());
        t.checkout = None;
        t.updated_ms = self.now();
        self.save(t).await?;

        self.event(
            t,
            actor,
            session,
            "stage",
            before.stage.clone(),
            t.stage.clone(),
        )
        .await;
        self.event(
            t,
            "system",
            session,
            "holder",
            None,
            Some(resolution.event_detail(role)),
        )
        .await;
        if t.owner != before.owner {
            self.event(
                t,
                actor,
                session,
                "owner",
                Some(before.owner.to_string()),
                Some(t.owner.to_string()),
            )
            .await;
        }
        if t.reviewer != before.reviewer {
            self.event(
                t,
                actor,
                session,
                "reviewer",
                before.reviewer.as_ref().map(ToString::to_string),
                t.reviewer.as_ref().map(ToString::to_string),
            )
            .await;
        }
        if t.where_ != before.where_ {
            self.event(
                t,
                actor,
                session,
                "where",
                before.where_.clone(),
                t.where_.clone(),
            )
            .await;
        }
        if t.state != before.state {
            self.event(
                t,
                actor,
                session,
                "state",
                Some(before.state.as_str().into()),
                Some(t.state.as_str().into()),
            )
            .await;
            if let Some(ref iid) = t.item {
                self.reconcile_item_state(iid, actor).await?;
            }
        }

        // D10: exactly one targeted wake carrying the rendered `<stage>` block.
        if t.state != TaskState::Blocked {
            let wake_reason = if stage.verdict {
                WakeReason::Review
            } else if resolution.reason == ResolveReason::PreviousHolder
                || (prev.is_some() && before.owner == t.owner)
            {
                WakeReason::Resumed
            } else {
                WakeReason::Assigned
            };
            let stage_block =
                render_stage_block(t, spec, stage, &resolution.holder, prev, round);
            self.wake_with_body(
                t,
                &resolution.holder,
                wake_reason,
                Some(&stage_block),
                actor,
            )
            .await;
        }

        Ok((before.state == TaskState::Doing).then_some(before))
    }

    /// Evaluate outgoing transitions of `stage`, update `rounds`, emit D13 events, and enter the
    /// target stage.
    #[allow(clippy::too_many_arguments)]
    async fn advance_from_stage(
        &mut self,
        t: &mut Task,
        spec: &GraphSpec,
        stage: &StageSpec,
        input: TransitionInput,
        note: Option<String>,
        output: Option<String>,
        actor: &str,
        session: Option<&str>,
    ) -> R<()> {
        match evaluate_transitions(stage, t, &input) {
            TransitionOutcome::Matched {
                target,
                edge_key,
                matched_label,
                round,
                exceeded_limit,
                original_to,
            } => {
                if !exceeded_limit
                    && let Some((r, _)) = round
                {
                    t.rounds.insert(edge_key, r);
                }
                let (ev_after, next_note, next_round) = if exceeded_limit {
                    let (_, lim) = round.unwrap_or((0, 0));
                    let limit_msg =
                        format!("round limit {lim} reached at {} → {original_to}", stage.id);
                    self.say(t, "system", &limit_msg).await;
                    (
                        format!(
                            "{} → {target} when {matched_label} (round limit {lim} reached)",
                            stage.id
                        ),
                        Some(limit_msg),
                        None,
                    )
                } else if let Some((r, l)) = round {
                    (
                        format!("{} → {target} when {matched_label} round {r}/{l}", stage.id),
                        note,
                        Some((r, l)),
                    )
                } else {
                    (
                        format!("{} → {target} when {matched_label}", stage.id),
                        note,
                        None,
                    )
                };
                self.event(t, actor, session, "transition", None, Some(ev_after))
                    .await;
                let prev = PrevStage {
                    stage: stage.id.clone(),
                    note: next_note,
                    output,
                };
                if let Some(left) = self
                    .enter_stage(t, spec, &target, Some(&prev), next_round, actor, session)
                    .await?
                {
                    self.note_left_doing(&left).await;
                }
            }
            TransitionOutcome::NoMatch => {
                let reason = "no transition matched".to_owned();
                self.event(
                    t,
                    actor,
                    session,
                    "transition",
                    None,
                    Some(format!("{} → manager ({reason})", stage.id)),
                )
                .await;
                self.say(
                    t,
                    "system",
                    &format!("no transition matched at stage {}", stage.id),
                )
                .await;
                let prev = PrevStage {
                    stage: stage.id.clone(),
                    note: Some(reason),
                    output,
                };
                if let Some(left) = self
                    .enter_stage(
                        t,
                        spec,
                        TARGET_MANAGER,
                        Some(&prev),
                        None,
                        "system",
                        session,
                    )
                    .await?
                {
                    self.note_left_doing(&left).await;
                }
            }
        }
        Ok(())
    }

    /// 243 D9: refusal text when an agent calls `disposition: review { reviewer }` on a graph task.
    pub async fn refuse_graph_review_disposition(&self, id: &TaskId) -> String {
        let Ok(t) = self.load(id).await else {
            return "graph task: finish the stage with disposition done".into();
        };
        let Some(pin) = t.graph.as_deref() else {
            return "graph task: finish the stage with disposition done".into();
        };
        let next_hint = if let Ok(resolved) = self.resolve_pinned_graph(pin).await
            && let Some(cur_id) = t.stage.as_deref()
            && let Some(cur) = resolved.spec.stage(cur_id)
            && let Some(next_v) = next_verdict_stage(&resolved.spec, cur)
        {
            let who = next_v
                .role
                .as_deref()
                .and_then(|r| t.assign.get(r).map(ToString::to_string))
                .or_else(|| t.reviewer.as_ref().map(|r| match r {
                    Owner::Agent(a) => a.clone(),
                    Owner::User => "user".into(),
                    Owner::System => "system".into(),
                }))
                .or_else(|| next_v.role.clone())
                .unwrap_or_else(|| "reviewer".into());
            format!(" — the graph sends it to {} ({who})", next_v.id)
        } else {
            String::new()
        };
        format!("this task runs graph {pin}; finish the stage with disposition done{next_hint}")
    }

    /// 243 D9: `disposition: done` on a graph task finishes the current non-verdict role stage
    /// and evaluates `next` (never closes the task directly; only `end` closes).
    pub async fn complete_stage_done(
        &mut self,
        id: &TaskId,
        note: Option<&str>,
        actor: &str,
        session: Option<&str>,
    ) -> R<Task> {
        let mut t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let id = &canonical_id;
        let _ = id;
        tools::project_gate::check_not_archived(t.project.as_deref())?;
        self.check_home(actor, &t)?;
        let pin = t
            .graph
            .clone()
            .ok_or_else(|| "task is freeform (no execution graph)".to_owned())?;
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            return Err(format!("task is {}", t.state.as_str()));
        }
        let resolved = self.resolve_pinned_graph(&pin).await?;
        let stage_id = t
            .stage
            .clone()
            .ok_or_else(|| "task has not entered a graph stage yet".to_owned())?;
        if stage_id == STAGE_MANAGER {
            return Err(
                "task is at @manager — call task_route to re-enter a stage or returned to escalate"
                    .into(),
            );
        }
        let stage = resolved
            .spec
            .stage(&stage_id)
            .ok_or_else(|| format!("unknown stage '{stage_id}' in graph '{pin}'"))?
            .clone();
        if stage.action.is_some() {
            return Err(format!(
                "stage '{stage_id}' is a mechanical action stage run by the engine"
            ));
        }
        if stage.verdict {
            return Err(format!(
                "stage '{stage_id}' requires a verdict (accept or send_back), not disposition done"
            ));
        }
        let holder = Self::current_stage_holder(&t, Some(&stage));
        if !acts_for(actor, &holder) {
            return Err(format!(
                "only the stage holder ({holder}) or the user may finish stage '{stage_id}'"
            ));
        }
        self.charge(actor, session, &t).await?;
        self.check_epoch(session, &t).await?;
        if let Some(agent) = actor.strip_prefix("agent:")
            && self.take_delivered(agent, id, session).is_some()
        {
            self.complete_wake(&mut t, agent, false).await?;
        }
        let entries = self.stage_entry_count(id, &stage_id).await?;
        let checks_done = self.stage_checks_done(id).await?;
        let input = TransitionInput {
            disposed_done: true,
            checks_done,
            stage_entries: entries,
            ..Default::default()
        };
        if let Some(n) = note.map(str::trim).filter(|s| !s.is_empty()) {
            self.say(&t, actor, n).await;
        }
        self.advance_from_stage(
            &mut t,
            &resolved.spec,
            &stage,
            input,
            note.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
            None,
            actor,
            session,
        )
        .await?;
        self.with_blocks(t).await
    }

    /// 243 D9: verdict (`accept` | `send_back`) from the holder of a `verdict: true` stage
    /// (also accepts `approve`/`refuse` mapping on `role: user` stages).
    pub async fn submit_verdict(
        &mut self,
        id: &TaskId,
        verdict: StageVerdict,
        note: Option<&str>,
        actor: &str,
        session: Option<&str>,
    ) -> R<Task> {
        let mut t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let id = &canonical_id;
        let _ = id;
        tools::project_gate::check_not_archived(t.project.as_deref())?;
        self.check_home(actor, &t)?;
        let pin = t
            .graph
            .clone()
            .ok_or_else(|| "task is freeform (no execution graph)".to_owned())?;
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            return Err(format!("task is {}", t.state.as_str()));
        }
        let resolved = self.resolve_pinned_graph(&pin).await?;
        let stage_id = t
            .stage
            .clone()
            .ok_or_else(|| "task has not entered a graph stage yet".to_owned())?;
        if stage_id == STAGE_MANAGER {
            return Err("task is at @manager — call task_route or returned".into());
        }
        let stage = resolved
            .spec
            .stage(&stage_id)
            .ok_or_else(|| format!("unknown stage '{stage_id}' in graph '{pin}'"))?
            .clone();
        let is_user_stage = stage.role.as_deref() == Some(ROLE_USER);
        if !stage.verdict && !is_user_stage {
            return Err(format!(
                "stage '{stage_id}' does not take a verdict; finish with disposition done"
            ));
        }
        let holder = Self::current_stage_holder(&t, Some(&stage));
        if !acts_for(actor, &holder) {
            return Err(format!(
                "only the stage holder ({holder}) or the user may submit a verdict on stage '{stage_id}'"
            ));
        }
        self.charge(actor, session, &t).await?;
        self.check_epoch(session, &t).await?;
        if let Some(agent) = actor.strip_prefix("agent:")
            && self.take_delivered(agent, id, session).is_some()
        {
            self.complete_wake(&mut t, agent, false).await?;
        }
        let clean_note = note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let thread_line = match &clean_note {
            Some(n) => format!("verdict {} on {}: {n}", verdict.as_str(), stage_id),
            None => format!("verdict {} on {}", verdict.as_str(), stage_id),
        };
        self.say(&t, actor, &thread_line).await;

        let entries = self.stage_entry_count(id, &stage_id).await?;
        let checks_done = self.stage_checks_done(id).await?;
        let user_decision = if is_user_stage {
            Some(match verdict {
                StageVerdict::Accept => UserDecision::Approve,
                StageVerdict::SendBack => UserDecision::Refuse,
            })
        } else {
            None
        };
        let input = TransitionInput {
            verdict: Some(verdict),
            user_decision,
            checks_done,
            stage_entries: entries,
            ..Default::default()
        };
        self.advance_from_stage(
            &mut t,
            &resolved.spec,
            &stage,
            input,
            clean_note,
            None,
            actor,
            session,
        )
        .await?;
        self.with_blocks(t).await
    }

    /// 243 D4: answer a `role: user` stage decision (`approve` / `refuse`).
    pub async fn submit_user_decision(
        &mut self,
        id: &TaskId,
        decision: UserDecision,
        note: Option<&str>,
        actor: &str,
        session: Option<&str>,
    ) -> R<Task> {
        let mut t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let id = &canonical_id;
        let _ = id;
        tools::project_gate::check_not_archived(t.project.as_deref())?;
        if !is_user(actor) && actor != "system" {
            return Err("only the user may answer a user stage decision".into());
        }
        let pin = t
            .graph
            .clone()
            .ok_or_else(|| "task is freeform (no execution graph)".to_owned())?;
        let resolved = self.resolve_pinned_graph(&pin).await?;
        let stage_id = t
            .stage
            .clone()
            .ok_or_else(|| "task has no active stage".to_owned())?;
        let stage = resolved
            .spec
            .stage(&stage_id)
            .ok_or_else(|| format!("unknown stage '{stage_id}' in graph '{pin}'"))?
            .clone();
        if stage.role.as_deref() != Some(ROLE_USER) {
            return Err(format!("stage '{stage_id}' is not a user stage"));
        }
        let entries = self.stage_entry_count(id, &stage_id).await?;
        let checks_done = self.stage_checks_done(id).await?;
        let verdict = if stage.verdict {
            Some(match decision {
                UserDecision::Approve => StageVerdict::Accept,
                UserDecision::Refuse => StageVerdict::SendBack,
            })
        } else {
            None
        };
        let input = TransitionInput {
            verdict,
            user_decision: Some(decision),
            checks_done,
            stage_entries: entries,
            ..Default::default()
        };
        let clean_note = note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.advance_from_stage(
            &mut t,
            &resolved.spec,
            &stage,
            input,
            clean_note,
            None,
            actor,
            session,
        )
        .await?;
        self.with_blocks(t).await
    }

    /// 243 D9: `disposition: returned { why }` — the one off-graph move an agent has.
    /// Hands the task to the caller's `reports_to` (or walks one level up from `@manager`,
    /// ending at the user).
    pub async fn return_to_manager(
        &mut self,
        id: &TaskId,
        why: &str,
        actor: &str,
        session: Option<&str>,
    ) -> R<Task> {
        let mut t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let id = &canonical_id;
        tools::project_gate::check_not_archived(t.project.as_deref())?;
        self.check_home(actor, &t)?;
        let pin = t
            .graph
            .clone()
            .ok_or_else(|| "returned disposition is only for tasks running a graph".to_owned())?;
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            return Err(format!("task is {}", t.state.as_str()));
        }
        let why = why.trim();
        if why.is_empty() {
            return Err("returned disposition requires a non-empty `why`".into());
        }
        let resolved = self.resolve_pinned_graph(&pin).await?;
        let cur_stage_spec = t
            .stage
            .as_deref()
            .and_then(|s| resolved.spec.stage(s))
            .cloned();
        let holder = Self::current_stage_holder(&t, cur_stage_spec.as_ref());
        if !acts_for(actor, &holder) && !self.in_line_actor(actor, &holder) {
            return Err(format!(
                "only the stage holder ({holder}) or its manager may return this task"
            ));
        }
        self.charge(actor, session, &t).await?;
        self.check_epoch(session, &t).await?;
        if let Some(agent) = actor.strip_prefix("agent:")
            && self.take_delivered(agent, id, session).is_some()
        {
            self.complete_wake(&mut t, agent, false).await?;
        }
        let from_stage = t
            .stage
            .clone()
            .unwrap_or_else(|| "start".to_owned());
        self.say(&t, actor, &format!("returned from {from_stage}: {why}"))
            .await;
        self.event(
            &t,
            actor,
            session,
            "transition",
            None,
            Some(format!("{from_stage} → @manager (returned: {why})")),
        )
        .await;
        let prev = PrevStage {
            stage: from_stage,
            note: Some(why.to_owned()),
            output: None,
        };
        if let Some(left) = self
            .enter_stage(
                &mut t,
                &resolved.spec,
                TARGET_MANAGER,
                Some(&prev),
                None,
                actor,
                session,
            )
            .await?
        {
            self.note_left_doing(&left).await;
        }
        self.with_blocks(t).await
    }

    /// 243 D9: an episode closing without a disposition (`no continuation`) on a graph task is
    /// treated as `returned` with that reason.
    pub(crate) async fn no_continuation_graph(
        &mut self,
        t: &mut Task,
        agent: &str,
        why: &str,
    ) -> R<()> {
        let Some(pin) = t.graph.clone() else {
            return Ok(());
        };
        let from_stage = t
            .stage
            .clone()
            .unwrap_or_else(|| "start".to_owned());
        self.say(t, "system", &format!("returned from {from_stage}: {why}"))
            .await;
        self.event(
            t,
            "system",
            None,
            "transition",
            None,
            Some(format!("{from_stage} → @manager (returned: {why})")),
        )
        .await;
        let actor_str = format!("agent:{agent}");
        let prev = PrevStage {
            stage: from_stage,
            note: Some(why.to_owned()),
            output: None,
        };
        let spec = match self.resolve_pinned_graph(&pin).await {
            Ok(r) => r.spec,
            Err(_) => {
                // Even if graph version is missing, still move to @manager safely.
                let before = t.clone();
                t.stage = Some(STAGE_MANAGER.to_owned());
                t.owner = self.manager_of(agent);
                t.checkout = None;
                t.state = TaskState::Todo;
                t.updated_ms = self.now();
                self.save(t).await?;
                self.event(
                    t,
                    "system",
                    None,
                    "stage",
                    before.stage.clone(),
                    t.stage.clone(),
                )
                .await;
                if before.state == TaskState::Doing {
                    self.note_left_doing(&before).await;
                }
                self.wake_with_body(t, &t.owner, WakeReason::Reassigned, None, "system")
                    .await;
                self.delivered
                    .retain(|_, d| !(d.agent == agent && d.task == t.id));
                return Ok(());
            }
        };
        if let Some(left) = self
            .enter_stage(t, &spec, TARGET_MANAGER, Some(&prev), None, &actor_str, None)
            .await?
        {
            self.note_left_doing(&left).await;
        }
        self.delivered
            .retain(|_, d| !(d.agent == agent && d.task == t.id));
        Ok(())
    }

    /// 243 D9: `task_route(id, stage, graph?, why)` — called by the `@manager` holder, any manager
    /// above it in the reporting line, or the user to re-enter any stage or switch graph (new pin,
    /// `rounds` cleared).
    #[allow(clippy::too_many_arguments)]
    pub async fn route_task(
        &mut self,
        id: &TaskId,
        stage: &str,
        new_graph: Option<&str>,
        why: &str,
        actor: &str,
        session: Option<&str>,
    ) -> R<Task> {
        let mut t = self.load(id).await?;
        let canonical_id = t.id.clone();
        let id = &canonical_id;
        let _ = id;
        tools::project_gate::check_not_archived(t.project.as_deref())?;
        self.check_home(actor, &t)?;
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            return Err(format!("task is {}", t.state.as_str()));
        }
        let why = why.trim();
        if why.is_empty() {
            return Err("task_route requires a non-empty `why`".into());
        }
        let target_stage = stage.trim();
        if target_stage.is_empty() {
            return Err("task_route requires a non-empty `stage`".into());
        }

        // Authority: holder of `@manager`, any manager above it, or the user/system.
        if !is_user(actor) && actor != "system" {
            if t.stage.as_deref() != Some(STAGE_MANAGER) {
                return Err(format!(
                    "task_route is only allowed when the task is at {STAGE_MANAGER} (currently {})",
                    t.stage.as_deref().unwrap_or("none")
                ));
            }
            if !acts_for(actor, &t.owner) && !self.in_line_actor(actor, &t.owner) {
                return Err(format!(
                    "only {} (or a manager above them, or the user) may route this task",
                    t.owner
                ));
            }
        }

        self.charge(actor, session, &t).await?;
        self.check_epoch(session, &t).await?;

        let from_stage = t
            .stage
            .clone()
            .unwrap_or_else(|| "none".to_owned());

        // Optional graph switch: new pin, `rounds` cleared (D9).
        if let Some(g) = new_graph.map(str::trim).filter(|s| !s.is_empty()) {
            if g == FREEFORM {
                let before_graph = t.graph.clone();
                t.graph = None;
                t.stage = None;
                t.rounds.clear();
                t.updated_ms = self.now();
                self.save(&t).await?;
                self.event(&t, actor, session, "graph", before_graph, None)
                    .await;
                self.say(&t, actor, &format!("routed to freeform: {why}"))
                    .await;
                return self.with_blocks(t).await;
            }
            let resolved = self.resolve_graph_for_filing(g).await?;
            let before_graph = t.graph.clone();
            t.graph = Some(resolved.pin.clone());
            t.rounds.clear();
            self.event(
                &t,
                actor,
                session,
                "graph",
                before_graph,
                t.graph.clone(),
            )
            .await;
        }

        let pin = t
            .graph
            .clone()
            .ok_or_else(|| "task has no execution graph (pass `graph` to attach one)".to_owned())?;
        let resolved = self.resolve_pinned_graph(&pin).await?;

        if target_stage != TARGET_END
            && target_stage != TARGET_MANAGER
            && resolved.spec.stage(target_stage).is_none()
        {
            return Err(format!(
                "graph '{}' has no stage '{target_stage}'",
                resolved.spec.name
            ));
        }

        self.say(
            &t,
            actor,
            &format!("routed {from_stage} → {target_stage}: {why}"),
        )
        .await;
        self.event(
            &t,
            actor,
            session,
            "transition",
            None,
            Some(format!("{from_stage} → {target_stage} (routed: {why})")),
        )
        .await;
        let prev = PrevStage {
            stage: from_stage,
            note: Some(why.to_owned()),
            output: None,
        };
        if let Some(left) = self
            .enter_stage(
                &mut t,
                &resolved.spec,
                target_stage,
                Some(&prev),
                None,
                actor,
                session,
            )
            .await?
        {
            self.note_left_doing(&left).await;
        }
        self.with_blocks(t).await
    }

    /// Record `action_start` event right before spawning a mechanical stage action (243 D11, D13).
    pub async fn record_action_start(&self, id: &TaskId, stage_id: &str) -> R<()> {
        let t = self.load(id).await?;
        self.event(
            &t,
            "system",
            None,
            "action_start",
            None,
            Some(stage_id.to_owned()),
        )
        .await;
        Ok(())
    }

    /// Complete a mechanical action stage, log `action_end` + folded output tail, update `tree`,
    /// evaluate action predicates (`exit_ok`/`exit_fail`/`exit`), and advance (243 D11, D13).
    pub async fn complete_action(
        &mut self,
        id: &TaskId,
        expected_stage: &str,
        result: ActionResult,
    ) -> R<Option<Task>> {
        let mut t = match self.load(id).await {
            Ok(t) => t,
            Err(_) => return Ok(None),
        };
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            return Ok(None);
        }
        if t.stage.as_deref() != Some(expected_stage) {
            // Task was already routed/moved while the action ran; ignore stale completion.
            return Ok(None);
        }
        let Some(pin) = t.graph.clone() else {
            return Ok(None);
        };
        let resolved = self.resolve_pinned_graph(&pin).await?;
        let Some(stage) = resolved.spec.stage(expected_stage).cloned() else {
            return Ok(None);
        };

        // Update tree if `worktree` created one or `cleanup` removed it.
        if let Some(new_tree) = result.tree.clone() {
            let before_tree = t.tree.as_ref().map(|tr| tr.path.clone());
            t.where_ = Some(new_tree.engine.clone());
            t.tree = Some(new_tree);
            t.updated_ms = self.now();
            self.save(&t).await?;
            self.event(
                &t,
                "system",
                None,
                "tree",
                before_tree,
                t.tree.as_ref().map(|tr| tr.path.clone()),
            )
            .await;
        } else if result.cleared_tree && t.tree.is_some() {
            let before_tree = t.tree.as_ref().map(|tr| tr.path.clone());
            t.tree = None;
            t.updated_ms = self.now();
            self.save(&t).await?;
            self.event(&t, "system", None, "tree", before_tree, None)
                .await;
        }

        let status_label = result.status_label();
        self.event(
            &t,
            "system",
            None,
            "action_end",
            Some(expected_stage.to_owned()),
            Some(status_label.clone()),
        )
        .await;

        let tail = result.output_tail.trim();
        if !tail.is_empty() {
            let folded = format!(
                "<details><summary>action {expected_stage}: {status_label}</summary>\n\n```\n{tail}\n```\n</details>"
            );
            self.say(&t, "system", &folded).await;
        }

        let entries = self.stage_entry_count(id, expected_stage).await?;
        let input = TransitionInput {
            exit_code: result.exit_code,
            action_failed: result.failed,
            stage_entries: entries,
            ..Default::default()
        };
        self.advance_from_stage(
            &mut t,
            &resolved.spec,
            &stage,
            input,
            None,
            (!tail.is_empty()).then(|| tail.to_owned()),
            "system",
            None,
        )
        .await?;
        Ok(Some(self.with_blocks(t).await?))
    }

    /// 243 D11 restart recovery: find every homed graph task sitting in a mechanical action stage
    /// (`state = doing`, `checkout = None`) — including actions killed mid-run (`action_start`
    /// without a subsequent `action_end`) — and re-queue them for execution.
    pub async fn recover_actions(&self) -> R<usize> {
        let candidates = self.store.graph_tasks_in_action().await.map_err(db)?;
        let mut queued = 0usize;
        for t in candidates {
            if !self.works(&t) {
                continue;
            }
            let Some(pin) = t.graph.as_deref() else {
                continue;
            };
            let Some(stage_id) = t.stage.as_deref() else {
                continue;
            };
            let Ok(resolved) = self.resolve_pinned_graph(pin).await else {
                continue;
            };
            let Some(stage) = resolved.spec.stage(stage_id) else {
                continue;
            };
            let Some(action) = &stage.action else {
                continue;
            };
            self.queue_action(PendingAction {
                task_id: t.id.clone(),
                stage_id: stage.id.clone(),
                action: action.clone(),
                params: t.params.clone(),
                tree: t.tree.clone(),
                lock: resolved.spec.lock.clone(),
            });
            queued += 1;
        }
        Ok(queued)
    }

    /// 243 D9: validate and execute `task_reassign` on a graph task.
    /// Allowed only to another eligible holder of the current stage's role (same stage);
    /// anything else is refused with `send it back to your manager (disposition returned)`.
    pub(crate) async fn reassign_graph(
        &mut self,
        t: &mut Task,
        to: Owner,
        why: &str,
        actor: &str,
        session: Option<&str>,
    ) -> R<Task> {
        let pin = t
            .graph
            .clone()
            .ok_or_else(|| "not a graph task".to_owned())?;
        let resolved = self.resolve_pinned_graph(&pin).await?;
        let stage_id = t
            .stage
            .clone()
            .ok_or_else(|| "send it back to your manager (disposition returned)".to_owned())?;
        if stage_id == STAGE_MANAGER {
            return Err("send it back to your manager (disposition returned)".into());
        }
        let stage = resolved
            .spec
            .stage(&stage_id)
            .ok_or_else(|| format!("unknown stage '{stage_id}' in graph '{pin}'"))?
            .clone();
        let Some(role) = stage.role.as_deref() else {
            return Err("send it back to your manager (disposition returned)".into());
        };
        let cur_holder = Self::current_stage_holder(t, Some(&stage));
        if !acts_for(actor, &cur_holder) {
            return Err(format!(
                "only the stage holder ({cur_holder}) or the user reassigns"
            ));
        }
        if to == cur_holder {
            return Err(format!("{to} already holds stage '{stage_id}'"));
        }
        // Check eligibility for the stage's role via RosterSnapshot.
        if role == ROLE_USER {
            return Err("send it back to your manager (disposition returned)".into());
        }
        let Owner::Agent(ref target_agent) = to else {
            return Err("send it back to your manager (disposition returned)".into());
        };
        if let Some(router) = self.router.as_deref() {
            let snap = RosterSnapshot::from_router(router);
            let eligible = snap
                .agents
                .get(target_agent.as_str())
                .is_some_and(|a| a.is_eligible_for(role));
            if !eligible {
                return Err(format!(
                    "{to} is not an eligible holder for role '{role}'; send it back to your manager (disposition returned)"
                ));
            }
        }
        self.charge(actor, session, t).await?;
        self.check_epoch(session, t).await?;
        let before = t.clone();
        if stage.verdict {
            t.reviewer = Some(to.clone());
        } else {
            t.owner = to.clone();
            t.checkout = None;
            if t.state == TaskState::Doing {
                t.state = TaskState::Todo;
            }
        }
        t.updated_ms = self.now();
        if let Some(agent) = actor.strip_prefix("agent:")
            && self.take_delivered(agent, &t.id, session).is_some()
        {
            self.complete_wake(t, agent, false).await?;
        }
        self.save(t).await?;
        if t.owner != before.owner {
            self.event(
                t,
                actor,
                session,
                "owner",
                Some(before.owner.to_string()),
                Some(t.owner.to_string()),
            )
            .await;
        }
        if t.reviewer != before.reviewer {
            self.event(
                t,
                actor,
                session,
                "reviewer",
                before.reviewer.as_ref().map(ToString::to_string),
                t.reviewer.as_ref().map(ToString::to_string),
            )
            .await;
        }
        if t.state != before.state {
            if before.state == TaskState::Doing {
                self.note_left_doing(&before).await;
            }
            self.event(
                t,
                actor,
                session,
                "state",
                Some(before.state.as_str().into()),
                Some(t.state.as_str().into()),
            )
            .await;
        }
        self.event(
            t,
            "system",
            session,
            "holder",
            None,
            Some(format!("{target_agent} (role {role}, reassigned)")),
        )
        .await;
        self.say(t, actor, &format!("reassigned to {to}: {why}"))
            .await;
        if t.state != TaskState::Blocked {
            let reason = if stage.verdict {
                WakeReason::Review
            } else {
                WakeReason::Reassigned
            };
            let stage_block =
                render_stage_block(t, &resolved.spec, &stage, &to, None, None);
            self.wake_with_body(t, &to, reason, Some(&stage_block), actor)
                .await;
        }
        self.with_blocks(t.clone()).await
    }

    /// Helper: `true` if `actor` (`agent:<mgr>`) is above `who` (`Owner::Agent(a)`) in `reports_to`.
    fn in_line_actor(&self, actor: &str, who: &Owner) -> bool {
        let Some(mgr) = actor.strip_prefix("agent:") else {
            return false;
        };
        if !matches!(who, Owner::Agent(_)) {
            return false;
        }
        self.in_line(mgr, who)
    }

    /// Parse a stage decision key `decision:stage:<task_id>:<stage_id>` if `decision` matches.
    pub(crate) fn parse_stage_decision_key(decision: &str) -> Option<(TaskId, String)> {
        let rest = decision.strip_prefix(STAGE_DECISION_PREFIX)?;
        let (tid, stage) = rest.split_once(':')?;
        if tid.is_empty() || stage.is_empty() {
            return None;
        }
        Some((TaskId(tid.to_owned()), stage.to_owned()))
    }

    /// Interpret a user decision answer string as `Approve` or `Refuse` (243 D4).
    pub(crate) fn parse_user_decision_answer(answer: &str) -> Option<UserDecision> {
        let low = answer.trim().to_ascii_lowercase();
        if low == "approve"
            || low == "approved"
            || low == "accept"
            || low == "yes"
            || low.starts_with("approve ")
            || low.starts_with("approve:")
        {
            Some(UserDecision::Approve)
        } else if low == "refuse"
            || low == "refused"
            || low == "reject"
            || low == "rejected"
            || low == "no"
            || low.starts_with("refuse ")
            || low.starts_with("refuse:")
        {
            Some(UserDecision::Refuse)
        } else {
            None
        }
    }

    /// 243 §0.2: if a replicated terminal `done` state won under 242's policy while `stage` was
    /// still mid-graph, rewrite `stage` to `end` on touch.
    pub(crate) async fn reconcile_terminal_graph_stage(&self, t: &mut Task) -> R<()> {
        if t.graph.is_some()
            && t.state == TaskState::Done
            && t.stage.as_deref() != Some(STAGE_END)
            && self.works(t)
        {
            let before = t.stage.clone();
            t.stage = Some(STAGE_END.to_owned());
            t.updated_ms = self.now();
            self.save(t).await?;
            self.event(t, "system", None, "stage", before, t.stage.clone())
                .await;
        }
        Ok(())
    }

    /// Schedule automatic tree cleanup when a graph task is cancelled (243 D11).
    pub(crate) async fn maybe_cleanup_on_cancel(&self, t: &Task) {
        let Some(pin) = t.graph.as_deref() else {
            return;
        };
        let Some(tree) = &t.tree else {
            return;
        };
        if let Ok(resolved) = self.resolve_pinned_graph(pin).await
            && resolved.spec.cleanup
        {
            self.queue_cleanup(tree.clone());
        }
    }
}

/// Decision packet key for a `role: user` graph stage using `approve`/`refuse` predicates.
pub fn stage_decision_key(task_id: &TaskId, stage_id: &str) -> String {
    format!("{STAGE_DECISION_PREFIX}{}:{stage_id}", task_id.0)
}
