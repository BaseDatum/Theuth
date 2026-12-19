//! Subagent spawn, limits, stop/reparent and child turn bookkeeping.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;

impl Message<AgentEvent> for Agents {
    type Reply = ();

    async fn handle(&mut self, ev: AgentEvent, ctx: &mut Context<Self, Self::Reply>) {
        self.costs.observe(&ev); // 160: ledger / root dimension may have moved
        // 179: the cancel a pause's stop lands on an ACP child is no turn end
        // (it has no suspension of its own): no journal close, no result for
        // the parent — the un-pause re-prompts the open journal turn.
        if let AgentEvent::TurnFinished {
            session,
            stop_reason,
            ..
        } = &ev
            && stop_reason == "cancelled"
            && self.cut_by_pause(*session).await
        {
            tracing::info!(%session, "179: turn cut by the pause; resumes on un-pause");
            self.running.remove(session);
            self.running_turn_seq.remove(session);
            self.emit_activity_changed(*session).await;
            return;
        }
        // The re-prompted child's start: any cancel of the stopped actor came
        // before it on the bus, so a later `cancelled` is a real turn end.
        if let AgentEvent::TurnStarted { session, .. } | AgentEvent::TurnResumed { session, .. } =
            &ev
        {
            self.acp_cut.remove(session);
        }
        #[cfg(not(target_os = "ios"))]
        {
            self.acp_journal_event(&ev).await; // 146 D9
            if self.boot.is_some() {
                self.boot_child_event(&ev).await; // 146 D2
            }
        }
        match ev {
            // 109 LIVE: a turn resumed after a restart (`Turn::resume`)
            // publishes `TurnResumed`, never `TurnStarted`; for liveness it is
            // the start of a turn all the same.
            AgentEvent::TurnStarted {
                session,
                text,
                turn_seq,
                ..
            } => {
                self.disarm_usage_park(session);
                let cleaned = crate::approval_explain::scrub_last_user_message(&text);
                if !cleaned.is_empty() {
                    self.last_user_messages.insert(session, cleaned);
                }
                self.running_turn_seq.insert(session, turn_seq);
                self.turn_began(session, None, ctx.actor_ref().clone())
                    .await;
            }
            AgentEvent::TurnResumed {
                session,
                turn,
                interrupted_at,
                ..
            } => {
                self.disarm_usage_park(session);
                self.turn_began(
                    session,
                    Some((turn, interrupted_at)),
                    ctx.actor_ref().clone(),
                )
                .await;
            }
            AgentEvent::TurnSuspended {
                session,
                turn,
                reason,
                resume_at,
            } => {
                self.self_ref = Some(ctx.actor_ref().clone());
                self.running.remove(&session);
                self.running_turn_seq.remove(&session);
                self.emit_activity_changed(session).await;
                if reason == crate::loop_::USAGE_LIMIT_REASON
                    && let Some(at) = resume_at
                {
                    let is_live_acp = {
                        #[cfg(not(target_os = "ios"))]
                        {
                            matches!(self.live(session), Some(LiveActor::Acp(_)))
                        }
                        #[cfg(target_os = "ios")]
                        {
                            false
                        }
                    };
                    if !is_live_acp {
                        self.schedule_usage_resume(session, turn, at, ctx.actor_ref().clone());
                    }
                }
            }
            AgentEvent::TurnFinished {
                session,
                turn,
                stop_reason,
                ..
            } => {
                self.disarm_usage_park(session);
                self.turn_finished(session, turn, &stop_reason).await;
            }
            // Nested `python` calls (08 as-built): the only durable trace of
            // an inner call, since none enters the model's messages. The
            // repl publishes with a bus `tell`, so this write never sits on
            // the interpreter's path. A closed private id has no row (51 §4.4).
            AgentEvent::ToolCallStarted {
                session,
                call_id,
                name,
                args,
                ..
            } => {
                if store::inner_call_id(&call_id).is_some() {
                    if !self.closing.contains(&session)
                        && let Err(e) = self
                            .store_for(session)
                            .inner_call_started(session, &call_id, &name, &args)
                            .await
                    {
                        tracing::warn!(session = %session, "inner_call_started: {e:#}");
                    }
                } else {
                    self.streams
                        .on_tool_call_started(session, call_id, name, args);
                }
            }
            AgentEvent::ToolCallFinished {
                session,
                call_id,
                output,
                is_error,
                files,
                ..
            } => {
                if store::inner_call_id(&call_id).is_some() {
                    if !self.closing.contains(&session)
                        && let Err(e) = self
                            .store_for(session)
                            .inner_call_finished(session, &call_id, &output, is_error, &files)
                            .await
                    {
                        tracing::warn!(session = %session, "inner_call_finished: {e:#}");
                    }
                } else {
                    self.streams
                        .on_tool_call_finished(session, &call_id, is_error);
                }
            }
            // 178 W6: what a failed child turn hands its parent says why.
            AgentEvent::Error {
                session,
                turn: Some(turn),
                message,
            } if self
                .sessions
                .get(&session)
                .is_some_and(|l| l.parent.is_some()) =>
            {
                self.child_errors.insert((session, turn), message);
            }
            AgentEvent::ObservedChildChanged {
                parent,
                child,
                name,
                observed,
                ..
            } => {
                self.display_activity
                    .observed_changed(parent, child, name, observed.state);
                self.emit_activity_changed(child).await;
            }
            // `SessionDeleted` is only ever published by `DeleteSession`,
            // which bumps before replying; `TitleChanged` also comes from the
            // loop's title generation.
            AgentEvent::TitleChanged { .. }
            | AgentEvent::Compacted { .. }
            | AgentEvent::ContextChanged { .. } => self.search.invalidate(),
            _ => {}
        }
    }
}

/// 171 §9.3: the `kind` prefix that carries `wake: false` through `harness_outbox` and
/// `Msg::Harness` (139), whose rows and frames have no wake field.
pub const QUIET_KIND: &str = "quiet ";

/// `ask` → `Result<StopChildReceipt, String>`: stop one of `caller`'s direct
/// subagents (and its descendants / queued spawns), cancel in-flight turns,
/// drain queued follow-ups, optionally kill background jobs/PTYs and reminders,
/// and suppress the redundant `<subagent_result stop="cancelled">` echo.
#[derive(Clone, Debug)]
pub struct StopChild {
    /// Session invoking `stop_subagent`.
    pub caller: SessionId,
    /// Direct child name or canonical `session:<uuid>`.
    pub to: String,
    /// When `true`, immediately terminate local ACP harness subprocesses via
    /// `AcpChild::Shutdown` instead of waiting for the 5 s cancel grace (also
    /// shuts down an idle warm ACP harness).
    pub force: bool,
    /// When `true`, also kill background jobs/PTYs (`Jobs::KillSession`) and
    /// cancel pending reminders (`CancelReminders`) for every stopped session.
    pub kill_jobs: bool,
}

/// Outcome status of [`StopChild`] and [`OwnerStopSubagent`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum StopChildStatus {
    /// Active child (and any descendants) were cancelled or shut down.
    Stopped,
    /// Queued child spawn was dropped before starting.
    QueuedDropped,
    /// Child was already idle (no active turn or queued spawn).
    AlreadyIdle,
    /// Cancel was forwarded to a remote mesh node (asynchronous).
    StopRequestedRemote,
    /// Child is an observed (watch-only) session that cannot be cancelled.
    ObservedUnsupported,
}

/// Structured receipt returned by [`StopChild`], [`OwnerStopSubagent`], `stop_subagent`,
/// and `subagent_stop`.
#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct StopChildReceipt {
    /// Canonical `session:<uuid>` of the targeted child.
    pub child: String,
    /// Child's name (if any).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Terminal or dispatch status.
    pub status: StopChildStatus,
    /// Whether `force` was requested.
    pub force: bool,
    /// Number of descendants (excluding the child itself) that were stopped or dropped.
    pub descendants_stopped: usize,
    /// Whether background jobs/PTYs and reminders were killed for the stopped subtree.
    pub jobs_killed: bool,
}

impl Message<StopChild> for Agents {
    type Reply = Result<StopChildReceipt, String>;

    async fn handle(
        &mut self,
        m: StopChild,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<StopChildReceipt, String> {
        self.stop_child(m).await
    }
}

/// `ask` → `Result<StopChildReceipt, String>`: owner-authorized stop of any
/// session (and its descendants / queued spawns) on this engine, backing the
/// owner-only `subagent_stop` RPC (e.g. from the subagent board).
#[derive(Clone, Debug)]
pub struct OwnerStopSubagent {
    /// Target session to stop (with its descendants).
    pub session: SessionId,
    /// Immediately terminate local ACP harness subprocesses when `true`.
    pub force: bool,
    /// Kill background shell jobs/PTYs and cancel pending reminders when `true`.
    pub kill_jobs: bool,
}

impl Message<OwnerStopSubagent> for Agents {
    type Reply = Result<StopChildReceipt, String>;

    async fn handle(
        &mut self,
        m: OwnerStopSubagent,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<StopChildReceipt, String> {
        self.owner_stop_subagent(m).await
    }
}

/// `ask` → `Result<bool, String>`: re-point `child`'s parent session to
/// `new_parent` (when a task checkout transfers from a fenced stream to a
/// resume session). When `old_parent` is `Some`, only reparents if `child`'s
/// current parent matches `old_parent`. Returns `true` if updated or already
/// pointed at `new_parent`, `false` if skipped.
#[derive(Clone, Copy, Debug)]
pub struct ReparentChild {
    /// Subagent session to reparent.
    pub child: SessionId,
    /// Optional guard: only reparent when current parent matches this session.
    pub old_parent: Option<SessionId>,
    /// New parent session that now holds the task checkout.
    pub new_parent: SessionId,
}

impl Message<ReparentChild> for Agents {
    type Reply = Result<bool, String>;

    async fn handle(
        &mut self,
        m: ReparentChild,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<bool, String> {
        if m.child == m.new_parent {
            return Err("cannot reparent a session to itself".into());
        }
        let store = self.store_for(m.child);
        let child_row = store
            .session(m.child)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown child session:{}", m.child))?;
        let new_parent_row = store
            .session(m.new_parent)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown new parent session:{}", m.new_parent))?;
        let current_parent = self
            .sessions
            .get(&m.child)
            .and_then(|l| l.parent.as_ref().map(|(p, _)| *p))
            .or(child_row.parent);
        if let Some(expected) = m.old_parent
            && current_parent != Some(expected)
        {
            return Ok(false);
        }
        if current_parent == Some(m.new_parent) {
            self.rt
                .pause_all_gate()
                .inherit_owner_driven(m.new_parent, m.child);
            if !(new_parent_row.kind == SessionKind::Stream && new_parent_row.archived) {
                self.deliver_parked_to(m.child, m.new_parent).await;
            }
            return Ok(true);
        }
        store
            .reparent_session(m.child, m.new_parent)
            .await
            .map_err(|e| e.to_string())?;
        self.rt
            .pause_all_gate()
            .inherit_owner_driven(m.new_parent, m.child);
        if let Some(live) = self.sessions.get_mut(&m.child) {
            let name = live
                .parent
                .as_ref()
                .map(|(_, n)| n.clone())
                .or_else(|| child_row.name.clone())
                .unwrap_or_default();
            live.parent = Some((m.new_parent, name));
        }
        self.mirror(m.new_parent).await;
        self.mirror(m.child).await;
        if let Err(e) = self
            .communication
            .0
            .write()
            .reparent_child(m.child, m.new_parent)
        {
            tracing::warn!(
                child = %m.child,
                new_parent = %m.new_parent,
                "communication reparent_child failed: {e}"
            );
        }
        if let Some(old) = current_parent {
            child_waits::child_result_delivered(self, old, m.child).await;
            let mut moved = Vec::new();
            if let Some(list) = self.undelivered.get_mut(&old) {
                let mut kept = Vec::new();
                for u in list.drain(..) {
                    if u.child == m.child {
                        moved.push(u);
                    } else {
                        kept.push(u);
                    }
                }
                if kept.is_empty() {
                    self.undelivered.remove(&old);
                } else {
                    *list = kept;
                }
            }
            for u in moved {
                match self
                    .deliver_result(
                        u.child,
                        u.turn,
                        m.new_parent,
                        &u.text,
                        u.raw_text.as_deref(),
                        u.scope,
                        false,
                        false,
                        true,
                    )
                    .await
                {
                    Ok(true) => {
                        if let Some(raw) = u.raw_text {
                            self.child_delivery
                                .entry(u.child)
                                .or_default()
                                .last_delivered = Some(raw);
                        }
                    }
                    Ok(false) => {}
                    Err(reason) => {
                        self.result_refused(m.new_parent, &reason, true, u).await;
                    }
                }
            }
        }
        if !(new_parent_row.kind == SessionKind::Stream && new_parent_row.archived) {
            self.deliver_parked_to(m.child, m.new_parent).await;
        }
        tracing::info!(
            child = %m.child,
            old_parent = ?current_parent,
            new_parent = %m.new_parent,
            "reparented continuing child to new checkout holder"
        );
        Ok(true)
    }
}

/// `tell` / `ask`: flush any durably parked child results for `child` to the
/// archived stream's owner desk (never reopening the archived stream), when
/// no task claims `child` or the claiming task left `Doing` without a new
/// checkout.
#[derive(Clone, Copy, Debug)]
pub struct DeliverParkedChildResult {
    /// Child session whose parked archived-stream results should be delivered.
    pub child: SessionId,
    /// Optional explicit owner desk session (e.g. from the tasks desk router).
    /// When `None`, resolved from the archived stream's `stream_of` (falling
    /// back to the agent's current live desk session if retired).
    pub owner_desk: Option<SessionId>,
}

impl Message<DeliverParkedChildResult> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: DeliverParkedChildResult, _: &mut Context<Self, Self::Reply>) {
        let store = self.store_for(m.child).clone();
        let parked = match store.parked_exchanges_for_child(m.child).await {
            Ok(rows) if !rows.is_empty() => rows,
            Ok(_) => return,
            Err(e) => {
                tracing::error!(child = %m.child, "parked_exchanges_for_child: {e:#}");
                return;
            }
        };
        let Some(parked_recipient) = PeerAddress::local(&parked[0].receipt.to) else {
            return;
        };
        let Some(target) = self
            .resolve_owner_desk(&store, parked_recipient, m.owner_desk)
            .await
        else {
            match store
                .fail_parked_exchanges(m.child, "archived stream has no active owner desk")
                .await
            {
                Ok(receipts) => {
                    for r in &receipts {
                        self.peer_changed(r).await;
                    }
                }
                Err(e) => tracing::error!(child = %m.child, "fail_parked_exchanges: {e:#}"),
            }
            tracing::warn!(
                child = %m.child,
                %parked_recipient,
                "parked child result failed: archived stream has no active owner desk"
            );
            return;
        };
        // If `child` is still parented to the archived stream, reparent it to
        // `target` (the owner desk) so policy routing succeeds even across a
        // rotated desk and later turns never re-park on the archived stream.
        if target != parked_recipient {
            let child_row = store.session(m.child).await.ok().flatten();
            let current_parent = self
                .sessions
                .get(&m.child)
                .and_then(|l| l.parent.as_ref().map(|(p, _)| *p))
                .or_else(|| child_row.as_ref().and_then(|r| r.parent));
            if current_parent == Some(parked_recipient) {
                if let Err(e) = store.reparent_session(m.child, target).await {
                    tracing::warn!(child = %m.child, %target, "reparent_session to owner desk failed: {e:#}");
                } else {
                    self.rt
                        .pause_all_gate()
                        .inherit_owner_driven(target, m.child);
                    if let Some(live) = self.sessions.get_mut(&m.child) {
                        let name = live
                            .parent
                            .as_ref()
                            .map(|(_, n)| n.clone())
                            .or_else(|| child_row.and_then(|r| r.name))
                            .unwrap_or_default();
                        live.parent = Some((target, name));
                    }
                    self.mirror(target).await;
                    self.mirror(m.child).await;
                    if let Err(e) = self.communication.0.write().reparent_child(m.child, target) {
                        tracing::warn!(
                            child = %m.child,
                            %target,
                            "communication reparent_child to owner desk failed: {e}"
                        );
                    }
                    child_waits::child_result_delivered(self, parked_recipient, m.child).await;
                }
            }
        }
        self.deliver_parked_to(m.child, target).await;
    }
}

/// Whether a session at raw `depth` and `kind` may spawn subagents under
/// `agent.subagents.max_depth`.
pub(crate) fn can_spawn(depth: u8, kind: SessionKind, max_depth: u8) -> bool {
    effective_depth(depth, kind) < max_depth
}

/// `ask` → `Result<Option<u8>, String>`: `None` when `session` may spawn
/// subagents, or `Some(max_depth)` when it is at or above `agent.subagents.max_depth`.
pub(crate) struct SpawnLimit(pub SessionId);

impl Message<SpawnLimit> for Agents {
    type Reply = Result<Option<u8>, String>;

    async fn handle(
        &mut self,
        SpawnLimit(session): SpawnLimit,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (allowed, _, max_depth) = self.check_can_spawn(session).await?;
        Ok((!allowed).then_some(max_depth))
    }
}

impl Message<SpawnChild> for Agents {
    type Reply = Result<(String, SessionId, Option<String>), String>;

    async fn handle(&mut self, m: SpawnChild, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.self_ref.get_or_insert_with(|| ctx.actor_ref().clone());
        // 183 Z3-R4: a contact session spawns nothing, native or external, whatever its
        // allowlist says: a child is not a contact session itself (a turn's allowlist is the
        // turn's own session's), so it would carry the owner's tools back to the contact. The
        // supervisor's own record answers for inboxes (a registry that cannot answer does not
        // open the door); the registry for a contact turn in the spawner's session.
        let registry = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR).unwrap_or_default();
        let turn_contact = match &registry {
            Some(reg) => reg
                .ask(::tools::ContactScoped(m.parent))
                .await
                .unwrap_or(false),
            None => false,
        };
        if turn_contact || self.under_inbox(m.parent) {
            return Err("subagents are not available to a contact".into());
        }
        // 51 §4.1: nothing of a private tree leaves the process.
        if m.agent.is_some() && self.private_member.contains_key(&m.parent) {
            return Err("remote agents are unavailable in a private session".into());
        }
        let (allowed, depth, _) = self.check_can_spawn(m.parent).await?;
        if !allowed {
            return Err(format!("subagents are not available at depth {depth}"));
        }
        // 67 §8: `agent` is `[<harness>@]<engine>`; a mesh engine may be
        // named by its id prefix and is stored under its node name. A node
        // resolves `model` against its own catalog and enforces `tools`
        // itself; an external harness (here or on a node) takes `model` and
        // `effort` through its config options (75 §8: an effort it does not
        // list fails the spawn naming the list) and reads the ceiling only
        // as the first line of its brief.
        let m = SpawnChild {
            agent: m
                .agent
                .and_then(|a| crate::peers::canonical_agent(&self.nodes, &a)),
            ..m
        };
        let (harness, engine) = match m.agent.as_deref() {
            Some(a) => crate::peers::parse_agent(a)?,
            None => (None, ""),
        };
        let node = m.agent.is_some() && self.nodes.read().is_ok_and(|n| n.contains_key(engine));
        let external = harness.is_some() || (m.agent.is_some() && !node);
        // 183 Z3-R2 (M4): the spawner's ceiling right now — its own, an ancestor's — becomes a
        // native child's own cap (it never outlives it uncapped).
        let ceiling = match &registry {
            Some(reg) => reg
                .ask(::tools::EffectiveCap(m.parent))
                .await
                .ok()
                .flatten(),
            None => None,
        };
        // 251 §5: a child spawned in a chat-share guest's turn (or below such a child) keeps the
        // guest's deny set and the guest's card rules for its whole life, as it keeps the
        // ceiling. An external harness or another engine would enforce neither, so a guest's
        // turn spawns only theuth subagents. A registry that cannot answer refuses the spawn
        // (fail closed); one that is not running enforces no tool for anyone, as with no
        // registry at all.
        let guest_deny = match &registry {
            Some(reg) => match reg.ask(::tools::EffectiveDeny(m.parent)).await {
                Ok(d) => d,
                Err(kameo::error::SendError::ActorNotRunning(_)) => Vec::new(),
                Err(e) => return Err(format!("guest deny set: {e}")),
            },
            None => Vec::new(),
        };
        let guest = ::tools::guest_of(m.parent).await?;
        if (guest.is_some() || !guest_deny.is_empty()) && m.agent.is_some() {
            return Err("a shared chat's guest turn spawns only theuth subagents".into());
        }
        // The owner's overrides (any one) let the child exceed the spawner — never in a shared
        // chat's guest turn, whose limits the child keeps.
        let exceed = if guest.is_some() || !guest_deny.is_empty() {
            None
        } else {
            self.subagent_exceed_state(Some(m.parent)).await.reason()
        };
        if m.profiles.is_some() && node {
            return Err(
                "`profile` is not enforced on another engine; omit it, or spawn the subagent here"
                    .into(),
            );
        }
        // The child's tools: its requested profile (default: the spawner's own tools)
        // intersected with the spawner's effective tools, unless an override lets it exceed.
        // Resolved before the session exists, so an unknown profile spawns nothing.
        let now_ms = chrono::Utc::now().timestamp_millis();
        let parent_loadout = self.effective_loadout_of(m.parent).await;
        let requested = match &m.profiles {
            Some(names) => Some(tools::profiles::resolve_for_subject(
                &self.rt.data_dir,
                tools::SessionSubject::Scoped,
                Some(names.as_slice()),
                &[],
                &[],
                now_ms,
            )?),
            None => None,
        };
        let mut dropped = Vec::new();
        let mut exceeded = false;
        let child_loadout = match requested {
            None => parent_loadout.intersect(&tools::SessionLoadout::everything(now_ms), now_ms),
            Some(req) => {
                let bounded = parent_loadout.intersect(&req, now_ms);
                let lost = bounded.dropped_from(&req);
                if exceed.is_some() {
                    exceeded = !lost.is_empty();
                    req
                } else {
                    dropped = lost;
                    bounded
                }
            }
        };
        let requested_cap = m.cap;
        let over_ceiling = requested_cap.zip(ceiling).filter(|(r, c)| r > c);
        if let Some((r, c)) = over_ceiling {
            if exceed.is_some() {
                exceeded = true;
            } else {
                dropped.push(format!("risk ceiling {r} → {c}"));
            }
        }
        let cap_root = exceed.is_some() && over_ceiling.is_some();
        let m = SpawnChild {
            cap: child_cap(m.cap, ceiling, exceed.is_some()),
            ..m
        };
        let mut notices = Vec::new();
        if !dropped.is_empty() {
            notices.push(format!(
                "Its tools are limited to yours; dropped: {}. A subagent gets more than its parent only when the owner allows it (on your session, your agent, or Settings › Agent › Profiles).",
                dropped.join(", ")
            ));
        }
        if exceeded && let Some(why) = &exceed {
            notices.push(format!("It has more than your own tools: {why}."));
        }
        if let Some(model) = &m.model
            && m.agent.is_none()
        {
            let r = self.catalog.resolve(model, &*self.configured)?;
            if let Some(p) = &r.provider
                && !(self.configured)(Catalog::adapter(p))
            {
                return Err(format!(
                    "provider `{p}` has no credentials; list_models shows what is available"
                ));
            }
        }
        // The harness's own value list is the truth for an external harness.
        if let Some(e) = &m.effort
            && !external
            && e != "default"
            && effort_of(e).is_none()
        {
            return Err(format!(
                "unknown effort `{e}`; use low|medium|high|off|default or a token budget"
            ));
        }
        // Per-agent limits: enforce max_live_children, max_live_children_agent, and max_spawns_per_hour before creating the child.
        let limit_gate = self.limit_gate.read().clone();
        let spawn_lineage = if let Some(gate) = &limit_gate {
            let lineage = self.lineage_of(m.parent).await;
            let live = self.all_live_children(m.parent).await;
            if let LimitDecision::Refuse(reason) = gate.check_spawn(m.parent, &lineage, &live).await
            {
                return Err(reason);
            }
            Some(lineage)
        } else {
            None
        };
        let id = SessionId::new();
        let base = m.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
            let b = id.0.as_bytes();
            format!(
                "{}-{}",
                ADJECTIVES[b[14] as usize % ADJECTIVES.len()],
                NOUNS[b[15] as usize % NOUNS.len()]
            )
        });
        let mut name = base.clone();
        let mut n = 1;
        while self
            .store_for(m.parent)
            .child_by_name(m.parent, &name)
            .await
            .map_err(|e| e.to_string())?
            .is_some()
        {
            n += 1;
            name = format!("{base}-{n}");
        }
        let agent_name = m.agent.clone();
        self.session(
            Some(id),
            Some((m.parent, &name)),
            m.agent.map(|a| (a, m.cwd, m.cap, m.skills)),
            (m.model.as_deref(), m.effort.as_deref()),
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
        // Design 248 §6.2: persist role (explicit ≤ 3 words, else generated fallback) and fixed
        // spawn mission immediately so both native and external harness children carry identity.
        let explicit_role = m.role.as_deref().and_then(crate::identity::normalize_role);
        let initial_role = explicit_role
            .clone()
            .unwrap_or_else(|| crate::identity::fallback_role(&m.task, Some(&name)));
        let mission = crate::identity::extract_mission(&m.task);
        if let Err(e) = self
            .store_for(m.parent)
            .set_session_identity(id, Some(&initial_role), mission.as_deref())
            .await
        {
            tracing::warn!(child = %id, "save session identity: {e:#}");
        }
        // When the caller omitted `role` and auto-titling is enabled, ask the title model to
        // refine the fallback role from the spawn brief in the background (never blocking spawn).
        if explicit_role.is_none() && self.cfg.auto_title && !m.task.trim().is_empty() {
            let role_store = self.store_for(m.parent).clone();
            let brief_for_role: String = m.task.chars().take(600).collect();
            let fallback_for_role = initial_role.clone();
            let target = self
                .sessions
                .get(&m.parent)
                .and_then(|l| match &l.actor {
                    LiveActor::Native(a) => Some(a.clone()),
                    #[cfg(not(target_os = "ios"))]
                    LiveActor::Acp(_) => None,
                })
                .or_else(|| {
                    self.sessions.get(&id).and_then(|l| match &l.actor {
                        LiveActor::Native(a) => Some(a.clone()),
                        #[cfg(not(target_os = "ios"))]
                        LiveActor::Acp(_) => None,
                    })
                });
            if let Some(session_actor) = target {
                tokio::spawn(async move {
                    let cancel = tokio_util::sync::CancellationToken::new();
                    let res = session_actor
                        .ask(crate::approval_explain::ExplainSideCall {
                            system: crate::identity::ROLE_SYSTEM.to_owned(),
                            user: brief_for_role,
                            budget: crate::identity::ROLE_TIMEOUT,
                            max_tokens: crate::identity::ROLE_MAX_TOKENS,
                            cancel,
                        })
                        .await;
                    if let Ok(reply) = res
                        && let Some(refined) = crate::identity::parse_role_response(&reply.text)
                        && refined != fallback_for_role
                    {
                        let _ = role_store
                            .refine_session_role(id, &fallback_for_role, &refined)
                            .await;
                    }
                });
            }
        }
        // Round 5: spawned children (native and external ACP) inherit the parent's
        // owner-driven mark so the whole owner-driven subtree runs while paused.
        self.rt.pause_all_gate().inherit_owner_driven(m.parent, id);
        if let (Some(gate), Some(lineage)) = (&limit_gate, &spawn_lineage) {
            gate.record_spawned_child(lineage, id);
            gate.record_spawn_brief(m.parent, lineage, &m.task);
        }
        if agent_name.is_none() {
            let retention = if self.private_member.contains_key(&m.parent) {
                Retention::Private
            } else {
                Retention::Durable
            };
            let memory = self.resolve_subagent_memory(retention);
            self.apply_durable_memory(id, memory).await?;
        }
        if let (Some(_), Some(model)) = (&agent_name, &m.model) {
            self.requested_models.insert(id, model.clone());
        }
        if m.progress {
            self.child_delivery.entry(id).or_default().progress = true;
        }
        // 139 §7.4 (W3): the parent's `waits(child_result)` row.
        child_waits::child_spawned(self, m.parent, id, &m.call_id, agent_name.as_deref()).await;
        // Next to `inherit_approvals` in spirit: the ceiling is on the
        // registry before the child's first `ListTools`.
        if let Some(cap) = m.cap {
            self.install_cap(id, cap).await;
        }
        // An owner override let it ask above the spawner's ceiling: its own cap alone bounds it.
        if cap_root && let Some(reg) = &registry {
            let _ = reg
                .ask(tools::SetCapRoot {
                    session: id,
                    root: true,
                })
                .await;
        }
        // 251 §5: likewise the guest's deny set and card rules.
        if !guest_deny.is_empty()
            && let Some(reg) = &registry
        {
            reg.ask(tools::SetDeny {
                session: id,
                tools: Some(guest_deny),
            })
            .await
            .map_err(|e| format!("guest deny set: {e}"))?;
        }
        if let Some(g) = guest {
            tools::set_subagent_guest(id, g).await?;
        }
        // Its tools (resolved above): before the child's first ListTools.
        if let Err(e) = self
            .store_for(id)
            .save_session_loadout(id, &child_loadout)
            .await
        {
            tracing::warn!(child = %id, "save child loadout: {e:#}");
        }
        if let Some(reg) = &registry {
            let _ = reg
                .ask(tools::SetLoadout {
                    session: id,
                    loadout: Some(child_loadout),
                })
                .await;
        }
        // The roster's model (and harness) at once, so the parent's row needs no reload.
        let model = match self.store_for(m.parent).session(id).await {
            Ok(Some(row)) => Some(view::effective_model(&row, self.requested_models.get(&id)))
                .filter(|m| !m.is_empty()),
            _ => None,
        };
        self.rt
            .publish(AgentEvent::SubagentSpawned {
                parent: m.parent,
                child: id,
                name: name.clone(),
                cap: m.cap,
                agent: agent_name.clone(),
                model,
            })
            .await;
        // Spawned by a turn an A2A request scope owns (50 §6.3): the child
        // is that scope's work — explicitly, from the spawning turn, never
        // from whatever task happens to be active in the parent — until
        // `child_finished` settles the `child:<id>` row.
        if let Some(scope) = self.network_turn_scope(m.parent) {
            self.network_bind_work(scope, &format!("child:{id}")).await;
            self.owned_children.insert(
                id,
                OwnedChild {
                    scope,
                    cancelled: false,
                },
            );
        }
        // The child's initial assignment is admitted now, before the permit
        // wait: a child queued behind the cap already counts (47 §3.2), and
        // it opens the child's own reminder budget (`External`).
        let ticket = self.ledger.admit(id, InputOrigin::External, None);
        // Not enforceable on an external harness: the ceiling is the first line of its brief
        // instead (67 §8), with the profile, which bounds the theuth tools it reaches through
        // theuth's MCP server.
        let mut limits = Vec::new();
        if external {
            if let Some(cap) = m.cap {
                limits.push(format!("tools {cap}"));
            }
            if let Some(p) = m.profiles.as_ref().filter(|p| !p.is_empty()) {
                limits.push(format!("theuth tools: profile {}", p.join(" + ")));
            }
        }
        let text = if limits.is_empty() {
            m.task
        } else {
            format!("Limits: {}\n{}", limits.join("; "), m.task)
        };
        // 01 §2.6: the pool of the spawning tree — external for children
        // another harness or engine executes, native for ours.
        let pool = if external || node {
            Pool::External
        } else {
            Pool::Native
        };
        let root = self
            .store_for(m.parent)
            .root_of(m.parent)
            .await
            .unwrap_or(m.parent);
        let permits = self.tree_pools(root).get(pool).clone();
        let me = ctx.actor_ref().clone();
        if let Ok(permit) = permits.clone().try_acquire_owned() {
            let permit = SpawnPermit {
                pool,
                root,
                _permit: permit,
            };
            self.start_child_turn(id, Some(permit), text, ticket, Some(me))
                .await;
            return Ok((name, id, (!notices.is_empty()).then(|| notices.join("\n"))));
        }
        // Every slot is busy: the brief waits, and the parent is told.
        let notice = self.queued_notice(pool, root, &permits);
        let abort = tokio::spawn(async move {
            let Ok(permit) = permits.acquire_owned().await else {
                return;
            };
            let _ = me
                .tell(StartChildTurn {
                    child: id,
                    permit: SpawnPermit {
                        pool,
                        root,
                        _permit: permit,
                    },
                })
                .await;
        })
        .abort_handle();
        self.queued.insert(
            id,
            QueuedSpawn {
                abort,
                ticket,
                text,
                pool,
                root,
                since: Instant::now(),
                held: Vec::new(),
            },
        );
        notices.push(notice);
        Ok((name, id, Some(notices.join("\n"))))
    }
}

impl Message<StartChildTurn> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: StartChildTurn, ctx: &mut Context<Self, Self::Reply>) {
        let child = m.child;
        // Dropped meanwhile (stopped, closed, deleted; its ticket and work
        // settled then): the permit goes back untouched.
        let Some(q) = self.queued.remove(&child) else {
            return;
        };
        let waited = q.since.elapsed().as_secs();
        if waited > 300 {
            tracing::warn!(child = %child, pool = q.pool.name(), root = %short_id(q.root), waited, "queued child started");
        } else {
            tracing::info!(child = %child, pool = q.pool.name(), root = %short_id(q.root), waited, "queued child started");
        }
        let me = ctx.actor_ref().clone();
        self.start_child_turn(child, Some(m.permit), q.text, q.ticket, Some(me))
            .await;
        self.replay(child, q.held).await;
    }
}

impl Message<ChildTimedOut> for Agents {
    type Reply = ();

    /// 178 F2: only the timer of the child's current arm cancels it; a fire
    /// that lost the race with its turn's end (a stale arm) does nothing.
    async fn handle(
        &mut self,
        ChildTimedOut(child, arm): ChildTimedOut,
        _: &mut Context<Self, Self::Reply>,
    ) {
        if self
            .child_turns
            .get(&child)
            .is_some_and(|ct| ct.timer.is_some() && ct.arm == arm)
            && let Some(live) = self.sessions.get(&child)
        {
            self.timed_out.insert(child);
            self.ledger.bump(child);
            live.actor.tell_cancel(None).await;
        }
    }
}

/// `ask` → `Result<ChildResumed, String>` (75 §10, 146 D8): put a stopped
/// ACP child back in its harness context — a new harness process opened with
/// `session/load` on the row's stored ACP session id, its skills written
/// back into the cwd — through the same [`Agents::relaunch_acp_child`] the
/// boot pass uses. A child that was mid-prompt when it died (its last row a
/// prompt / dangling `ToolCall`, `Store::midprompt`) gets the respawn prompt
/// and continues its work (`Prompted`); a cancelled or idle one is only
/// reconnected (`Idle`; the 75 §10 cancelled note when its last turn was
/// cancelled). A live actor for the session is stopped first (its process
/// group dies with the connection: the 06 §8.3 orphan), so the next
/// `send_message` goes to the new process. Refused for a native session, a
/// remote node's session (its ACP session belongs to another engine) and a
/// row without a stored harness session id. Explicit user intent: the
/// parent's state is not a gate here (unlike the boot pass).
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Copy, Debug)]
pub struct ResumeChild {
    /// An ACP child.
    pub session: SessionId,
}

/// What [`ResumeChild`] did (146 D8): the toast's two sentences.
#[cfg(not(target_os = "ios"))]
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ChildResumed {
    /// The harness is back and was prompted to continue its interrupted task.
    Prompted,
    /// The harness is back in its context; it was idle, nothing to continue.
    Idle,
}

#[cfg(not(target_os = "ios"))]
impl Message<ResumeChild> for Agents {
    type Reply = Result<ChildResumed, String>;

    async fn handle(&mut self, m: ResumeChild, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            return Err(runtime::PAUSED_ERROR.into());
        }
        let row = self.stored(m.session).await?;
        if row.observed.is_some() {
            return Err(OBSERVED.into());
        }
        let Some(agent) = row.agent.as_deref() else {
            return Err("not an external harness; only an ACP child can be resumed".into());
        };
        let (_, engine) = crate::peers::parse_agent(agent)?;
        if !acp::load(&self.rt.data_dir)
            .map_err(|e| e.to_string())?
            .contains_key(engine)
        {
            return Err(format!(
                "`{agent}` is not a local harness in agents.yaml; a node's session cannot be resumed here"
            ));
        }
        if self
            .store
            .acp_session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .is_none()
        {
            return Err(format!(
                "{agent}: no harness session id stored; nothing to resume"
            ));
        }
        // The replayed turn ended `cancelled` — the last one this process
        // saw, or the one the shutdown below is about to cut — so the first
        // prompt tells the harness not to pick it up (75 §10).
        let mut cancelled = self
            .last_stop
            .get(&m.session)
            .is_some_and(|(r, _)| r == "cancelled");
        if let Some(Live {
            actor: LiveActor::Acp(a),
            ..
        }) = self.sessions.remove(&m.session)
            && a.is_alive()
        {
            cancelled |= a.ask(IsRunning).await.unwrap_or(false);
            let _ = a.tell(crate::acp_child::Shutdown).await;
            a.wait_for_shutdown().await;
        }
        // 146 D8: a child killed mid-prompt (an engine restart, a crashed
        // harness) continues its task; the button must not "do nothing".
        let midprompt = !cancelled
            && self
                .store
                .midprompt(m.session)
                .await
                .map_err(|e| e.to_string())?;
        let first = if cancelled {
            acp_resume::Continue::Cancelled
        } else if midprompt {
            acp_resume::Continue::Prompt
        } else {
            acp_resume::Continue::Idle
        };
        self.relaunch_acp_child(m.session, first).await?;
        tracing::info!(session = %m.session, ?first, "146: resume_child");
        Ok(if midprompt {
            ChildResumed::Prompted
        } else {
            ChildResumed::Idle
        })
    }
}
/// 176 A1: longest one child's park probe may take; a busy child mailbox
/// is skipped this round rather than holding this one.
#[cfg(not(target_os = "ios"))]
const PARK_PROBE: Duration = Duration::from_secs(2);

/// `tell` (176 A1): park every external ACP child idle at least `.0` — its
/// harness process stopped, its row kept; the next input resumes it
/// through `session()` → `acp_session` (`session/load`), the path a
/// restart's lazy resume takes. The handler only snapshots; the Jobs ask
/// and the probes run on a task ([`park_round`]) that reports
/// [`ParkRound`]. Until then the candidates are in `Agents.parking`, where
/// `route` and `enqueue_peer` hold their inputs, so nothing is told into a
/// mailbox that is about to stop.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Copy, Debug)]
pub struct ParkIdle(pub Duration);

#[cfg(not(target_os = "ios"))]
impl Message<ParkIdle> for Agents {
    type Reply = ();

    async fn handle(&mut self, ParkIdle(after): ParkIdle, ctx: &mut Context<Self, ()>) {
        let children: Vec<(SessionId, ActorRef<AcpChild>, bool)> = self
            .sessions
            .iter()
            .filter_map(|(id, l)| match &l.actor {
                LiveActor::Acp(a) if a.is_alive() && !self.parking.contains_key(id) => {
                    let pending = self.running.contains(id)
                        || self.approvals.contains_key(id)
                        || self.waits.values().any(|w| w.session == *id)
                        || self.child_turns.contains_key(id)
                        || self.queued.contains_key(id);
                    Some((*id, a.clone(), pending))
                }
                _ => None,
            })
            .collect();
        if children.is_empty() {
            return;
        }
        for (id, ..) in &children {
            self.parking.insert(*id, Vec::new());
        }
        let me = ctx.actor_ref().clone();
        tokio::spawn(async move {
            let round = park_round(children, after).await;
            let _ = me.tell(ParkRound(round)).await;
        });
    }
}

/// 176 A1, off the mailbox: the Jobs counts, then every child probed at
/// once, each bounded by [`PARK_PROBE`]. `(session, actor, parked)` per
/// candidate; a Jobs actor that does not answer parks none this round.
#[cfg(not(target_os = "ios"))]
async fn park_round(
    children: Vec<(SessionId, ActorRef<AcpChild>, bool)>,
    after: Duration,
) -> Vec<(SessionId, kameo::actor::ActorId, bool)> {
    let ids: Vec<SessionId> = children.iter().map(|(id, ..)| *id).collect();
    // No Jobs actor, or a stopped one, runs no jobs (`activity_for` reads it
    // the same way).
    let counts = match ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR) {
        Ok(Some(jobs)) => {
            match tokio::time::timeout(PARK_PROBE, jobs.ask(tools::JobCounts(ids))).await {
                Ok(r) => Some(r.unwrap_or_default()),
                Err(_) => None,
            }
        }
        _ => Some(HashMap::new()),
    };
    futures::future::join_all(children.into_iter().map(|(id, actor, pending)| {
        let jobs = counts.as_ref().map(|c| {
            let (jobs, ptys) = c.get(&id).copied().unwrap_or_default();
            u32::from(jobs) + u32::from(ptys)
        });
        async move {
            let parked = match jobs {
                Some(jobs) => {
                    let probe = crate::acp_child::ParkIfIdle {
                        after,
                        pending,
                        jobs,
                        until: Instant::now() + PARK_PROBE,
                    };
                    matches!(
                        tokio::time::timeout(PARK_PROBE, actor.ask(probe)).await,
                        Ok(Ok(true))
                    )
                }
                None => false,
            };
            (id, actor.id(), parked)
        }
    }))
    .await
}

#[cfg(not(target_os = "ios"))]
impl Message<ParkRound> for Agents {
    type Reply = ();

    async fn handle(&mut self, ParkRound(round): ParkRound, _: &mut Context<Self, ()>) {
        for (id, actor, parked) in round {
            // Gone from `parking`: the session was deleted meanwhile.
            let Some(held) = self.parking.remove(&id) else {
                continue;
            };
            let same = self
                .sessions
                .get(&id)
                .is_some_and(|l| matches!(&l.actor, LiveActor::Acp(a) if a.id() == actor));
            if parked && same {
                self.sessions.remove(&id);
                self.parked.insert(id, Instant::now());
            }
            self.replay(id, held).await;
        }
    }
}
