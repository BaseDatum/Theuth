//! Design doc 155 §4.2 / §5: the supervisor side of the activity monitor —
//! a child's stall episode ([`ChildStalled`]) rendered as `<child_stalled>`
//! to the parent, `wait_peer` registration ([`WaitPeer`]), the settlement
//! check every state transition runs ([`Agents::check_peer_waits`]), and the
//! boot re-arm of `waits(peer_state)` rows ([`Agents::rebuild_peer_waits`]).
//! Wrappers `child_stalled` / `peer_state` live beside `job_idle` in
//! `supervisor.rs`.

use std::time::{Duration, Instant};

use chrono::Utc;
use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use runtime::SessionId;
use serde_json::json;
use tokio::sync::oneshot;
use tools::{WaitKind, WaitRow};
use uuid::Uuid;

use super::{Agents, Target, child_stalled, peer_state};
use crate::AGENT_ACTOR;
#[cfg(test)]
use crate::activity::{BlockingWaitCount, RegisteredConsumedCount};
use crate::activity::{
    ChildStalled, DropPeerMessageWait, GetPeerWord, PeerFacts, PeerMessageCondition,
    PeerMessageWait, PeerMessageWaitOutcome, PeerMessageWaitResult, PeerStateWord, PeerWait,
    PeerWaitRegistered, ReleaseWaitedMessage, SettleWaitedCall, StallPhase,
    WAIT_PEER_MAX_TIMEOUT_SECS, WaitPeer, WaitPeerMessage, peer_state_of,
};
use crate::communication::{PeerMessageState, WAITS_PER_HARNESS, WAITS_PER_SESSION};
use crate::store::Scope;

/// `tell` (internal, 155 §5.3): a `wait_peer`'s deadline passed; settles
/// `timeout` when the wait is still registered.
struct PeerWaitDue {
    caller: SessionId,
    child: SessionId,
}

/// One §5.1 word with how long it has held (`since_secs`, 0 when unknown).
struct Word {
    word: PeerStateWord,
    since_secs: u64,
}

impl Agents {
    /// The §5.1 facts for `child`, or `None` when its session row is gone.
    /// `live` is a live actor; `dead` is folded into it (a child whose
    /// connection failed for good stops right after, `acp_child.rs`).
    async fn peer_facts(&self, child: SessionId) -> Option<PeerFacts> {
        let row = self.store.session(child).await.ok().flatten()?;
        let store = self.store_for(child);
        let ask = store
            .questions_pending(child)
            .await
            .is_ok_and(|q| !q.is_empty());
        let result_delivered = !self
            .store
            .child_waits(Scope::Here)
            .await
            .unwrap_or_default()
            .iter()
            .any(|w| w.target == child.to_string());
        // A native child reports its own turn end; an ACP child's entry says.
        let reports = match &row.agent {
            None => crate::activity::Reports {
                permission: true,
                turn_end: true,
                session_load: true,
            },
            #[cfg(not(target_os = "ios"))]
            Some(agent) => crate::peers::parse_agent(agent)
                .ok()
                .and_then(|(_, engine)| {
                    acp::load(&self.rt.data_dir)
                        .ok()?
                        .get(engine)
                        .map(acp::Entry::reports)
                })
                .unwrap_or_default(),
            #[cfg(target_os = "ios")]
            Some(_) => crate::activity::Reports::default(),
        };
        Some(PeerFacts {
            live: self
                .sessions
                .get(&child)
                .is_some_and(|l| l.actor.is_alive()),
            dead: false,
            running: self.running.contains(&child),
            approval: self.approvals.contains_key(&child),
            ask,
            requires_action: row
                .observed
                .as_ref()
                .is_some_and(|o| o.state == crate::ObservedState::RequiresAction),
            stalled_secs: self.activity.stalled_secs(child, Instant::now()),
            result_delivered,
            queued: self.ledger.activity(child).is_some(),
            reports,
        })
    }

    /// `peer_state_of` over [`Self::peer_facts`] with the word's age (§5.3).
    async fn peer_word(&self, child: SessionId) -> Word {
        let Some(f) = self.peer_facts(child).await else {
            return Word {
                word: PeerStateWord::NotRunning,
                since_secs: 0,
            };
        };
        let word = peer_state_of(&f);
        let now_ms = Utc::now().timestamp_millis().max(0) as u64;
        let since_secs = match word {
            PeerStateWord::Blocked => self
                .approvals
                .get(&child)
                .map_or(0, |(.., at)| now_ms.saturating_sub(*at) / 1000),
            PeerStateWord::Stalled => f.stalled_secs.unwrap_or(0),
            PeerStateWord::Idle | PeerStateWord::Done => self
                .last_stop
                .get(&child)
                .map_or(0, |(_, at)| (Utc::now() - *at).num_seconds().max(0) as u64),
            PeerStateWord::Running => self.child_turns.get(&child).map_or(0, |t| {
                (Utc::now() - t.started_at).num_seconds().max(0) as u64
            }),
            PeerStateWord::NotRunning | PeerStateWord::Timeout => 0,
        };
        Word { word, since_secs }
    }

    /// `to` as one of `caller`'s direct children: `(child, name)` (§5.2).
    /// Resolves through `store_for(caller)` so private-tree children are found
    /// too, and fails closed with an opaque error for anything that is not a
    /// direct child of `caller`.
    pub(crate) async fn resolve_child(
        &self,
        caller: SessionId,
        to: &str,
    ) -> Result<(SessionId, String), String> {
        let not_child = || format!("{to} is not one of your children");
        let store = self.store_for(caller);
        if let Some(id) = to.strip_prefix("session:") {
            let child: SessionId = id.parse().map_err(|_| not_child())?;
            let row = store
                .session(child)
                .await
                .ok()
                .flatten()
                .filter(|r| r.parent == Some(caller))
                .ok_or_else(not_child)?;
            return Ok((child, row.name.unwrap_or_else(|| child.to_string())));
        }
        match store.child_by_name(caller, to).await {
            Ok(Some(child)) => Ok((child, to.to_owned())),
            _ => Err(not_child()),
        }
    }

    /// Drop every `wait_peer` registered by or targeting any session in
    /// `targets` (clearing its durable `waits` row without waking the caller),
    /// and resolve any live blocking `wait_peer` targeting or owned by them as
    /// `not_running`.
    pub(crate) async fn clear_peer_waits_for(&mut self, targets: &[SessionId]) {
        let keys: Vec<(SessionId, SessionId)> = self
            .activity
            .waits
            .keys()
            .filter(|(caller, child)| targets.contains(caller) || targets.contains(child))
            .copied()
            .collect();
        let mut callers = Vec::new();
        for key in keys {
            if let Some(w) = self.activity.waits.remove(&key) {
                if let Err(e) = self.store.wait_clear(w.caller, &w.call_id).await {
                    tracing::warn!(session = %w.caller, "wait_clear(peer_state): {e:#}");
                }
                if !targets.contains(&w.caller) && !callers.contains(&w.caller) {
                    callers.push(w.caller);
                }
            }
        }
        self.expire_blocking_waits("stopped", |w| {
            targets.contains(&w.caller) || targets.contains(&w.target)
        });
        for caller in callers {
            self.recheck_suppressed_for(caller).await;
        }
    }

    /// Resolve a blocking `wait_peer` (`final` / `replied:<id>`): returns
    /// immediately if a matching message already arrived (claiming an
    /// `accepted` exchange directly so it is not also delivered as a
    /// `<message>`) or if the target is already finished/gone; otherwise
    /// registers a live oneshot waiter without blocking the supervisor actor.
    pub(crate) async fn register_peer_message_wait(
        &mut self,
        m: WaitPeerMessage,
    ) -> Result<PeerMessageWaitOutcome, String> {
        if m.conditions.is_empty() {
            return Err("wait_peer: `until` must be non-empty".into());
        }
        let wants_final = m.conditions.contains(&PeerMessageCondition::Final);
        let (target, name) = match self.resolve_child(m.session, &m.to).await {
            Ok(pair) => pair,
            Err(child_err) if !wants_final => match self.resolve(m.session, &m.to).await {
                Ok(Target::Local(peer)) => {
                    let store = self.store_for(m.session);
                    let label = store
                        .session(peer)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|r| r.name)
                        .unwrap_or_else(|| format!("session:{peer}"));
                    (peer, label)
                }
                Ok(_) => {
                    return Err(format!("wait_peer: {} is not a local peer", m.to));
                }
                Err(_) => return Err(format!("wait_peer: {child_err}")),
            },
            Err(e) => return Err(format!("wait_peer: {e}")),
        };

        // 1. Check whether a matching message ALREADY arrived before wait_peer
        // was called. For `accepted` exchanges, claim them directly via
        // `consume_exchange_direct` so any queued PeerInput in the parent's
        // steer queue drops them as `already settled` (no double delivery).
        // Only set `consumed_by_this_call = true` when THIS call actually
        // transitioned the row `accepted -> consumed`; re-reads of rows that
        // were already `consumed` keep `consumed_by_this_call = false` so a
        // later cancel cannot flip another consumer's exchange back to
        // `accepted`.
        let store = self.store_for(m.session);
        for &cond in &m.conditions {
            match cond {
                PeerMessageCondition::Replied(req_id) => {
                    if let Ok(Some((rec, row_gen))) =
                        store.latest_reply_from(target, m.session, req_id).await
                    {
                        let mut consumed_by_this_call = false;
                        if rec.receipt.state == PeerMessageState::Accepted {
                            if let Ok(Some(r)) = store
                                .consume_exchange_direct(rec.receipt.id, m.session, row_gen)
                                .await
                            {
                                self.peer_changed(&r).await;
                                consumed_by_this_call = true;
                                self.record_consumed_for_call(
                                    m.session,
                                    &m.enclosing_call_id,
                                    rec.receipt.id,
                                );
                            }
                            self.enqueued.remove(&rec.receipt.id);
                        }
                        return Ok(PeerMessageWaitOutcome::Ready(
                            PeerMessageWaitResult::Replied {
                                child: target,
                                name,
                                id: rec.receipt.id,
                                reply_to: req_id,
                                text: rec.text,
                                already_arrived: true,
                                consumed_by_this_call,
                                timeout_secs: 0,
                                clamped: false,
                            },
                        ));
                    }
                    // Also handle owner_answer / already-replied original exchange.
                    if let Ok(Some(orig)) = store.peer_record(m.session, req_id).await
                        && orig.receipt.state == PeerMessageState::Replied
                        && orig.receipt.to == format!("session:{target}")
                        && let Some(reply_text) = orig.receipt.reply
                    {
                        return Ok(PeerMessageWaitOutcome::Ready(
                            PeerMessageWaitResult::Replied {
                                child: target,
                                name,
                                id: orig.receipt.id,
                                reply_to: req_id,
                                text: reply_text,
                                already_arrived: true,
                                consumed_by_this_call: false,
                                timeout_secs: 0,
                                clamped: false,
                            },
                        ));
                    }
                }
                PeerMessageCondition::Final => {
                    if let Ok(Some((rec, row_gen))) =
                        store.latest_child_result(target, m.session, true).await
                    {
                        let consumed_by_this_call = if let Ok(Some(r)) = store
                            .consume_exchange_direct(rec.receipt.id, m.session, row_gen)
                            .await
                        {
                            self.peer_changed(&r).await;
                            self.record_consumed_for_call(
                                m.session,
                                &m.enclosing_call_id,
                                rec.receipt.id,
                            );
                            true
                        } else {
                            false
                        };
                        self.enqueued.remove(&rec.receipt.id);
                        return Ok(PeerMessageWaitOutcome::Ready(
                            PeerMessageWaitResult::Final {
                                child: target,
                                name,
                                id: rec.receipt.id,
                                text: rec.text,
                                already_arrived: true,
                                consumed_by_this_call,
                                timeout_secs: 0,
                                clamped: false,
                            },
                        ));
                    }
                }
            }
        }

        // 2. Check whether the target is already finished or gone.
        let facts = self.peer_facts(target).await;
        let word = self.peer_word(target).await.word;
        let in_flight = self.running.contains(&target)
            || self.queued.contains_key(&target)
            || self.ledger.activity(target).is_some()
            || facts.as_ref().is_some_and(|f| !f.result_delivered);

        if wants_final && !in_flight {
            if let Ok(Some((rec, _))) = store.latest_child_result(target, m.session, false).await {
                return Ok(PeerMessageWaitOutcome::Ready(
                    PeerMessageWaitResult::Final {
                        child: target,
                        name,
                        id: rec.receipt.id,
                        text: rec.text,
                        already_arrived: true,
                        consumed_by_this_call: false,
                        timeout_secs: 0,
                        clamped: false,
                    },
                ));
            }
            if m.conditions.len() == 1 {
                let reason = if word == PeerStateWord::NotRunning {
                    "child is not running and has no final message".to_owned()
                } else {
                    "child is already idle with no turn in flight and no final message".to_owned()
                };
                return Ok(PeerMessageWaitOutcome::Ready(
                    PeerMessageWaitResult::NotRunning {
                        child: target,
                        name,
                        child_state: word,
                        reason,
                        timeout_secs: 0,
                        clamped: false,
                    },
                ));
            }
        }

        if !wants_final {
            // If every awaited request id is already terminal without a reply
            // (failed or suppressed), a reply can never arrive.
            let mut all_dead_requests = true;
            let mut terminal_reason = None;
            for &cond in &m.conditions {
                if let PeerMessageCondition::Replied(req_id) = cond {
                    if let Ok(Some(orig)) = store.peer_record(m.session, req_id).await
                        && matches!(
                            orig.receipt.state,
                            PeerMessageState::Failed | PeerMessageState::Suppressed
                        )
                    {
                        terminal_reason = Some(format!(
                            "message {req_id} is {} and will not receive a reply",
                            orig.receipt.state.as_str()
                        ));
                    } else {
                        all_dead_requests = false;
                    }
                }
            }
            if all_dead_requests && let Some(reason) = terminal_reason {
                return Ok(PeerMessageWaitOutcome::Ready(
                    PeerMessageWaitResult::NotRunning {
                        child: target,
                        name,
                        child_state: word,
                        reason,
                        timeout_secs: 0,
                        clamped: false,
                    },
                ));
            }
            // If the target has no live actor, nothing in flight, and no pending
            // inbox messages, it is already gone and cannot reply.
            let has_pending = store
                .pending_exchanges(target, 1)
                .await
                .is_ok_and(|v| !v.is_empty());
            if word == PeerStateWord::NotRunning && !in_flight && !has_pending {
                return Ok(PeerMessageWaitOutcome::Ready(
                    PeerMessageWaitResult::NotRunning {
                        child: target,
                        name,
                        child_state: word,
                        reason: "peer is not running".to_owned(),
                        timeout_secs: 0,
                        clamped: false,
                    },
                ));
            }
        }

        // 3. Register a live in-memory oneshot waiter (same pattern as
        // `send_message{await_reply}`).
        if self.activity.blocking_waits.len() >= WAITS_PER_HARNESS {
            return Err(format!(
                "wait_peer: busy ({WAITS_PER_HARNESS} blocking waits already active)"
            ));
        }
        if self
            .activity
            .blocking_waits
            .values()
            .filter(|w| w.caller == m.session)
            .count()
            >= WAITS_PER_SESSION
        {
            return Err(format!(
                "wait_peer: busy (this session already has {WAITS_PER_SESSION} blocking waits)"
            ));
        }
        self.mirror(target).await;
        self.mirror(m.session).await;
        // The write guard drops at the end of this statement; `route_error` reads.
        let routed = self.communication.0.write().route(target, m.session);
        let generation =
            routed.map_err(|e| format!("wait_peer: {}", self.route_error(target, m.session, e)))?;
        let wait_id = Uuid::now_v7();
        let (tx, rx) = oneshot::channel();
        self.activity.blocking_waits.insert(
            wait_id,
            PeerMessageWait {
                id: wait_id,
                caller: m.session,
                enclosing_call_id: m.enclosing_call_id,
                target,
                name: name.clone(),
                conditions: m.conditions,
                generation,
                tx,
            },
        );
        Ok(PeerMessageWaitOutcome::Pending {
            wait_id,
            child: target,
            name,
            rx,
        })
    }

    /// Settle every live blocking `wait_peer(..., until=["final"])` for
    /// `(parent, child)`. Returns `true` when at least one live waiter took
    /// the message (so the caller should mark it `consumed` directly and skip
    /// `enqueue_peer` to avoid double delivery). When `take_ownership` is
    /// `true`, the first live waiter whose channel accepts the result receives
    /// `consumed_by_this_call = true`; when `false` (e.g. `parent_answered`),
    /// no waiter may later release the exchange on cancel/drop.
    pub(crate) fn settle_final_waits(
        &mut self,
        parent: SessionId,
        child: SessionId,
        id: Uuid,
        text: &str,
        take_ownership: bool,
    ) -> bool {
        let ids: Vec<Uuid> = self
            .activity
            .blocking_waits
            .values()
            .filter(|w| {
                w.caller == parent
                    && w.target == child
                    && w.conditions.contains(&PeerMessageCondition::Final)
            })
            .map(|w| w.id)
            .collect();
        let mut taken = false;
        for wait_id in ids {
            if let Some(w) = self.activity.blocking_waits.remove(&wait_id) {
                let owns = take_ownership && !taken;
                let res = PeerMessageWaitResult::Final {
                    child,
                    name: w.name,
                    id,
                    text: text.to_owned(),
                    already_arrived: false,
                    consumed_by_this_call: owns,
                    timeout_secs: 0,
                    clamped: false,
                };
                if w.tx.send(res).is_ok() {
                    taken = true;
                    if owns {
                        self.record_consumed_for_call(w.caller, &w.enclosing_call_id, id);
                    }
                }
            }
        }
        taken
    }

    /// Settle every live blocking `wait_peer(..., until=["replied:<reply_to>"])`
    /// for `(caller, from)`. Returns `true` when at least one live waiter took
    /// the reply (so the caller should mark it `consumed` directly and skip
    /// `enqueue_peer` to avoid double delivery). When `take_ownership` is
    /// `true`, the first live waiter whose channel accepts the result receives
    /// `consumed_by_this_call = true`; when `false` (e.g. `await_reply` or
    /// `owner_answer` already settled another waiter), no waiter may later
    /// release the exchange on cancel/drop.
    pub(crate) fn settle_reply_waits(
        &mut self,
        caller: SessionId,
        from: SessionId,
        reply_to: Uuid,
        id: Uuid,
        text: &str,
        take_ownership: bool,
    ) -> bool {
        let cond = PeerMessageCondition::Replied(reply_to);
        let ids: Vec<Uuid> = self
            .activity
            .blocking_waits
            .values()
            .filter(|w| w.caller == caller && w.target == from && w.conditions.contains(&cond))
            .map(|w| w.id)
            .collect();
        let mut taken = false;
        for wait_id in ids {
            if let Some(w) = self.activity.blocking_waits.remove(&wait_id) {
                let owns = take_ownership && !taken;
                let res = PeerMessageWaitResult::Replied {
                    child: from,
                    name: w.name,
                    id,
                    reply_to,
                    text: text.to_owned(),
                    already_arrived: false,
                    consumed_by_this_call: owns,
                    timeout_secs: 0,
                    clamped: false,
                };
                if w.tx.send(res).is_ok() {
                    taken = true;
                    if owns {
                        self.record_consumed_for_call(w.caller, &w.enclosing_call_id, id);
                    }
                }
            }
        }
        taken
    }

    /// Resolve every live `Final` blocking waiter for `(parent, child)` as
    /// `not_running` when the child finished without delivering a final message
    /// (stopped, cancelled, missing result, communication off).
    pub(crate) fn fail_final_waits(
        &mut self,
        parent: SessionId,
        child: SessionId,
        child_state: PeerStateWord,
        reason: &str,
    ) {
        let ids: Vec<Uuid> = self
            .activity
            .blocking_waits
            .values()
            .filter(|w| {
                w.caller == parent
                    && w.target == child
                    && w.conditions.contains(&PeerMessageCondition::Final)
            })
            .map(|w| w.id)
            .collect();
        for wait_id in ids {
            if let Some(w) = self.activity.blocking_waits.remove(&wait_id) {
                let _ = w.tx.send(PeerMessageWaitResult::NotRunning {
                    child,
                    name: w.name,
                    child_state,
                    reason: reason.to_owned(),
                    timeout_secs: 0,
                    clamped: false,
                });
            }
        }
    }

    /// Expire every live blocking `wait_peer` matching `pred` as `not_running`.
    pub(crate) fn expire_blocking_waits(
        &mut self,
        reason: &str,
        pred: impl Fn(&PeerMessageWait) -> bool,
    ) {
        let ids: Vec<Uuid> = self
            .activity
            .blocking_waits
            .values()
            .filter(|w| pred(w))
            .map(|w| w.id)
            .collect();
        for wait_id in ids {
            if let Some(w) = self.activity.blocking_waits.remove(&wait_id) {
                let _ = w.tx.send(PeerMessageWaitResult::NotRunning {
                    child: w.target,
                    name: w.name,
                    child_state: PeerStateWord::NotRunning,
                    reason: reason.to_owned(),
                    timeout_secs: 0,
                    clamped: false,
                });
            }
        }
    }

    /// Register `exchange_id` as directly consumed (`consumed_by_this_call == true`)
    /// by `(caller, enclosing_call_id)` so either an early cancel/drop or the
    /// enclosing tool call's terminal settlement (`SettleWaitedCall`) owns its
    /// single release token.
    pub(crate) fn record_consumed_for_call(
        &mut self,
        caller: SessionId,
        enclosing_call_id: &str,
        exchange_id: Uuid,
    ) {
        let entry = self
            .activity
            .consumed_by_call
            .entry((caller, enclosing_call_id.to_owned()))
            .or_default();
        if !entry.contains(&exchange_id) {
            entry.push(exchange_id);
        }
    }

    /// Claim and remove `exchange_id` from `(caller, enclosing_call_id)`'s
    /// release registry. Returns `true` iff this caller won the single release
    /// token (preventing double-release between `BlockingWaitGuard`,
    /// `call_wait_peer` cancel arms, and `Turn::finish_batch`).
    pub(crate) fn claim_consumed_for_call(
        &mut self,
        caller: SessionId,
        enclosing_call_id: &str,
        exchange_id: Uuid,
    ) -> bool {
        let key = (caller, enclosing_call_id.to_owned());
        let Some(ids) = self.activity.consumed_by_call.get_mut(&key) else {
            return false;
        };
        let Some(pos) = ids.iter().position(|id| *id == exchange_id) else {
            return false;
        };
        ids.swap_remove(pos);
        if ids.is_empty() {
            self.activity.consumed_by_call.remove(&key);
        }
        true
    }

    /// Release an exchange that was directly consumed for a blocking
    /// `wait_peer` (when the wait or its enclosing call was cancelled or
    /// dropped before its terminal output was stored): verify route and policy
    /// revision FIRST, then flip `consumed -> accepted` and enqueue normal
    /// `<message>` intake for `caller`.
    pub(crate) async fn release_waited_message(&mut self, caller: SessionId, exchange_id: Uuid) {
        let store = self.store_for(caller);
        let Some((from, row_gen)) = (match store
            .direct_consumed_exchange_route(exchange_id, caller)
            .await
        {
            Ok(meta) => meta,
            Err(e) => {
                tracing::warn!(session = %caller, id = %exchange_id, "direct_consumed_exchange_route: {e:#}");
                return;
            }
        }) else {
            return;
        };
        let Some(from_session) = crate::communication::PeerAddress::local(&from) else {
            return;
        };
        self.mirror(from_session).await;
        self.mirror(caller).await;
        // Check route and policy revision BEFORE mutating `peer_exchanges` so
        // a blocked route or post-admission revision bump (50 §2.2/§8) leaves
        // the row untouched in `consumed` state (still readable via
        // `peer_message` or an idle `wait_peer`) instead of stranding an
        // un-enqueued `accepted` row.
        let routed = self.communication.0.write().route(from_session, caller);
        let Ok(generation) = routed else {
            return;
        };
        if generation.revision() as i64 != row_gen {
            return;
        }
        let released = match self
            .store_for(caller)
            .release_consumed_exchange(exchange_id, caller)
            .await
        {
            Ok(Some(pair)) => pair,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(session = %caller, id = %exchange_id, "release_consumed_exchange: {e:#}");
                return;
            }
        };
        let (record, released_gen) = released;
        self.peer_changed(&record.receipt).await;
        if generation.revision() as i64 != released_gen {
            return;
        }
        if !self.enqueued.insert(record.receipt.id) {
            return;
        }
        if let Err(reason) = self.enqueue_peer(record, generation, false, false).await {
            self.enqueued.remove(&exchange_id);
            tracing::warn!(
                session = %caller,
                id = %exchange_id,
                "release_waited_message: enqueue_peer failed ({reason}); leaving exchange accepted"
            );
        }
    }

    /// 155 §5.2: the body of the `WaitPeer` handler; `me` arms the timeout
    /// (looked up when `None`).
    pub(crate) async fn register_peer_wait(
        &mut self,
        m: WaitPeer,
        me: Option<ActorRef<Agents>>,
    ) -> Result<PeerWaitRegistered, String> {
        let (child, name) = self
            .resolve_child(m.session, &m.to)
            .await
            .map_err(|e| format!("wait_peer: {e}"))?;
        if m.until.is_empty() || m.until.iter().any(|w| !w.waitable()) {
            return Err(
                "wait_peer: `until` must be a non-empty subset of blocked|idle|done|stalled".into(),
            );
        }
        if m.timeout_secs == Some(0) {
            return Err("wait_peer: `timeout_secs` must be at least 1".into());
        }
        let clamped = m
            .timeout_secs
            .is_some_and(|n| n > WAIT_PEER_MAX_TIMEOUT_SECS);
        let effective_timeout = m.timeout_secs.map(|n| n.min(WAIT_PEER_MAX_TIMEOUT_SECS));
        let facts = self
            .peer_facts(child)
            .await
            .ok_or_else(|| format!("wait_peer: {} is not one of your children", m.to))?;
        if !facts.reports.turn_end
            && m.until
                .iter()
                .any(|w| matches!(w, PeerStateWord::Idle | PeerStateWord::Done))
        {
            return Err(format!(
                "wait_peer: {name}'s harness does not report turn end; wait on blocked|stalled or use send_message{{await_reply}}"
            ));
        }
        let Word { word, since_secs } = self.peer_word(child).await;
        if word == PeerStateWord::NotRunning {
            return Err(format!(
                "wait_peer: {name} (session:{child}) is not running"
            ));
        }
        let holds = satisfies(&m.until, word);
        if holds {
            return Ok(PeerWaitRegistered {
                child,
                name,
                state: word,
                holds,
                since_secs,
                timeout_secs: effective_timeout,
                clamped,
            });
        }
        // One wait per (caller, child): the previous row goes with its entry.
        if let Some(old) = self.activity.waits.remove(&(m.session, child))
            && old.call_id != m.call_id
        {
            let _ = self.store.wait_clear(old.caller, &old.call_id).await;
        }
        let now = Instant::now();
        let deadline = effective_timeout.map(Duration::from_secs);
        let row = WaitRow {
            session: m.session,
            tool_call_id: m.call_id.clone(),
            kind: WaitKind::PeerState,
            target: child.to_string(),
            deadline: deadline
                .map(|d| Utc::now() + chrono::Duration::from_std(d).unwrap_or_default()),
            payload: json!({
                "until": m.until,
                "name": name,
                "since_ms": Utc::now().timestamp_millis().max(0),
            }),
        };
        if let Err(e) = self.store.wait_put(&row).await {
            return Err(format!("wait_peer: journal: {e:#}"));
        }
        let deadline = deadline.map(|d| now + d);
        self.activity.waits.insert(
            (m.session, child),
            PeerWait {
                caller: m.session,
                call_id: m.call_id,
                child,
                name: name.clone(),
                until: m.until,
                deadline,
                since: now,
            },
        );
        if let Some(at) = deadline {
            arm_peer_wait(me, m.session, child, at);
        }
        Ok(PeerWaitRegistered {
            child,
            name,
            state: word,
            holds: false,
            since_secs,
            timeout_secs: effective_timeout,
            clamped,
        })
    }

    /// Settle one wait: clear the row, drop the entry, wake the caller with
    /// `<peer_state>` (§5.3).
    async fn settle_peer_wait(
        &mut self,
        key: (SessionId, SessionId),
        word: PeerStateWord,
        since_secs: u64,
        body: String,
    ) {
        let Some(w) = self.activity.waits.remove(&key) else {
            return;
        };
        if let Err(e) = self.store.wait_clear(w.caller, &w.call_id).await {
            tracing::warn!(session = %w.caller, "wait_clear(peer_state): {e:#}");
        }
        let wrapped = peer_state(
            &w.name,
            w.child,
            word,
            since_secs,
            &body,
            chrono::Local::now(),
        );
        self.inject(
            w.caller,
            &format!("session:{}", w.child),
            body,
            wrapped,
            None,
        )
        .await;
    }

    /// 155 §5.3: recompute the §5.1 word for `child` and settle every
    /// registered wait it satisfies (or every wait on a `not_running` child).
    pub(crate) async fn check_peer_waits(&mut self, child: SessionId) {
        let keys: Vec<(SessionId, SessionId)> = self
            .activity
            .waits
            .keys()
            .filter(|(_, c)| *c == child)
            .copied()
            .collect();
        let has_blocking = self
            .activity
            .blocking_waits
            .values()
            .any(|w| w.target == child);
        if keys.is_empty() && !has_blocking {
            return;
        }
        let Word { word, since_secs } = self.peer_word(child).await;
        let gone = word == PeerStateWord::NotRunning;
        let row_gone = gone && self.store.session(child).await.ok().flatten().is_none();
        if gone && has_blocking {
            let why = if row_gone {
                "its session no longer exists"
            } else {
                "it has no live actor (closed, lost or replaced)"
            };
            self.expire_blocking_waits(why, |w| w.target == child);
        }
        for key in keys {
            let Some(w) = self.activity.waits.get(&key) else {
                continue;
            };
            let body = if gone {
                let why = if row_gone {
                    "its session no longer exists"
                } else {
                    "it has no live actor (closed, lost or replaced)"
                };
                format!("{} is gone: {why}.", w.name)
            } else if satisfies(&w.until, word) {
                word_body(word, &w.name, since_secs)
            } else {
                continue;
            };
            self.settle_peer_wait(key, word, since_secs, body).await;
        }
    }

    /// `PeerWaitDue`: the deadline passed and the wait is still there.
    async fn peer_wait_due(&mut self, caller: SessionId, child: SessionId) {
        let key = (caller, child);
        let Some(w) = self.activity.waits.get(&key) else {
            return;
        };
        let now = Instant::now();
        let Some(deadline) = w.deadline.filter(|d| *d <= now) else {
            return;
        };
        let after = deadline.saturating_duration_since(w.since).as_secs();
        let Word { word, .. } = self.peer_word(child).await;
        let body = format!(
            "{} is still {} after {after} s.",
            self.activity.waits[&key].name,
            word.as_str()
        );
        self.settle_peer_wait(key, PeerStateWord::Timeout, after, body)
            .await;
    }

    /// 155 §5.4: boot — `Store::peer_state_waits(Scope::Here)` → re-arm,
    /// `timeout` or `not_running` each row. After `rearm_reminders_for`,
    /// before `resume_scan`. A child is a respawn candidate when it is
    /// mid-prompt or a `child_result` row still targets it (the sets
    /// `respawn_acp_children` reads); its first transition after the
    /// respawn runs `check_peer_waits` — no actor is live yet here.
    pub(crate) async fn rebuild_peer_waits(&mut self) {
        let rows = match self.store.peer_state_waits(Scope::Here).await {
            Ok(rows) => rows,
            Err(e) => return tracing::error!("155: peer_state_waits: {e:#}"),
        };
        if rows.is_empty() {
            return;
        }
        let child_rows = self
            .store
            .child_waits(Scope::Here)
            .await
            .unwrap_or_default();
        let now = Utc::now();
        let now_ms = now.timestamp_millis().max(0) as u64;
        let inow = Instant::now();
        for w in rows {
            let Ok(child) = w.target.parse::<SessionId>() else {
                let _ = self.store.wait_clear(w.session, &w.tool_call_id).await;
                continue;
            };
            let until: Vec<PeerStateWord> =
                serde_json::from_value(w.payload["until"].clone()).unwrap_or_default();
            let name = w.payload["name"]
                .as_str()
                .map_or_else(|| child.to_string(), str::to_owned);
            let since_ms = w.payload["since_ms"].as_u64().unwrap_or(now_ms);
            let since = inow - Duration::from_millis(now_ms.saturating_sub(since_ms));
            // `Some(None)`: a deadline already past.
            let left = w.deadline.map(|d| (d - now).to_std().ok());
            let key = (w.session, child);
            self.activity.waits.insert(
                key,
                PeerWait {
                    caller: w.session,
                    call_id: w.tool_call_id,
                    child,
                    name: name.clone(),
                    until,
                    deadline: left.flatten().map(|d| inow + d),
                    since,
                },
            );
            let row = self.store.session(child).await.ok().flatten();
            // Quiet children (N1): an idle child with `last_stop` set and no
            // open turn keeps its `child_result` wait across restart without
            // being mid-turn — mirror `respawn_acp_children`'s `last_stop`
            // filter so `rebuild_peer_waits` agrees with boot respawn.
            let has_open_turn = self.store.open_turn(child).await.ok().flatten().is_some();
            let has_child_wait = child_rows.iter().any(|c| c.target == w.target)
                && !matches!(self.store.last_stop(child).await, Ok(Some(_)));
            let candidate = row.is_some()
                && (self
                    .sessions
                    .get(&child)
                    .is_some_and(|l| l.actor.is_alive())
                    || has_open_turn
                    || has_child_wait
                    || self.store.midprompt(child).await.unwrap_or(false));
            if !candidate {
                let why = if row.is_none() {
                    "its session no longer exists"
                } else {
                    "it was not running when the engine restarted"
                };
                self.settle_peer_wait(
                    key,
                    PeerStateWord::NotRunning,
                    0,
                    format!("{name} is gone: {why}."),
                )
                .await;
            } else if let Some(None) = left {
                let after = w.deadline.map_or(0, |d| {
                    (d.timestamp_millis().max(0) as u64).saturating_sub(since_ms) / 1000
                });
                self.settle_peer_wait(
                    key,
                    PeerStateWord::Timeout,
                    after,
                    format!(
                        "{name} was still running after {after} s (the engine restarted meanwhile)."
                    ),
                )
                .await;
            } else if let Some(Some(d)) = left {
                arm_peer_wait(None, w.session, child, inow + d);
            }
        }
    }
}

/// `word` ends a wait on `until`: the word itself, or `done` for a wait on
/// `idle` (done is idle with the result delivered, §5.1).
fn satisfies(until: &[PeerStateWord], word: PeerStateWord) -> bool {
    until.contains(&word) || (word == PeerStateWord::Done && until.contains(&PeerStateWord::Idle))
}

/// The one-line reason of a `<peer_state>` for a waitable word (§5.3).
fn word_body(word: PeerStateWord, name: &str, since_secs: u64) -> String {
    match word {
        PeerStateWord::Done => {
            format!("{name} is done: its result was delivered to you and nothing is queued for it.")
        }
        PeerStateWord::Idle => {
            format!("{name} is idle: its turn ended and it can be prompted again.")
        }
        PeerStateWord::Blocked => format!(
            "{name} is blocked: an unanswered permission ask or question is keyed to it (for {since_secs} s)."
        ),
        PeerStateWord::Stalled => format!(
            "{name} is stalled: no session update for {since_secs} s and no tool call in progress."
        ),
        other => format!("{name} is {}.", other.as_str()),
    }
}

/// One `tokio` sleep per wait (§5.3): `PeerWaitDue` at `deadline`; `me` is
/// looked up when not given (boot). No actor (tests) → no timer.
fn arm_peer_wait(
    me: Option<ActorRef<Agents>>,
    caller: SessionId,
    child: SessionId,
    deadline: Instant,
) {
    let Some(me) = me.or_else(|| ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten()) else {
        return;
    };
    tokio::spawn(async move {
        tokio::time::sleep_until(deadline.into()).await;
        let _ = me.tell(PeerWaitDue { caller, child }).await;
    });
}

/// The guidance sentence of `<child_stalled>` per phase (§4.1).
fn stall_body(name: &str, phase: StallPhase, quiet_secs: u64) -> String {
    match phase {
        StallPhase::NoFirstUpdate => format!(
            "{name}'s prompt was delivered {quiet_secs} s ago and nothing came back; the harness may be loading or stuck at startup. Ask it what it is doing with send_message, wait on it with wait_peer, or check its session with session_read."
        ),
        StallPhase::Silent => format!(
            "{name} has sent no session update for {quiet_secs} s and no tool call is in progress. Ask it what it is doing with send_message, wait on it with wait_peer, or check its session with session_read; a child mid-build usually answers."
        ),
    }
}

impl Message<ChildStalled> for Agents {
    type Reply = ();

    /// 155 §4.2: `Some` records the episode and injects `<child_stalled>`
    /// into the parent; `None` clears it. Either way `check_peer_waits`.
    async fn handle(&mut self, m: ChildStalled, _: &mut Context<Self, Self::Reply>) {
        self.child_stalled(m).await;
    }
}

impl Agents {
    /// The body of the `ChildStalled` handler.
    pub(crate) async fn child_stalled(&mut self, m: ChildStalled) {
        match m.stall {
            Some(stall) => {
                self.activity
                    .stalls
                    .insert(m.child, (stall.phase, Instant::now()));
                // A root ACP session has no parent: recorded, nobody woken.
                if let Some((parent, name)) =
                    self.sessions.get(&m.child).and_then(|l| l.parent.clone())
                {
                    let body = stall_body(&name, stall.phase, stall.quiet_secs);
                    let wrapped = child_stalled(
                        &name,
                        m.child,
                        stall.phase,
                        stall.quiet_secs,
                        &stall.last,
                        &body,
                        chrono::Local::now(),
                    );
                    self.inject(parent, &format!("session:{}", m.child), body, wrapped, None)
                        .await;
                }
            }
            None => {
                self.activity.stalls.remove(&m.child);
            }
        }
        self.check_peer_waits(m.child).await;
    }
}

impl Message<WaitPeer> for Agents {
    type Reply = Result<PeerWaitRegistered, String>;

    /// 155 §5.2: resolve `to` among the caller's children (pinned), validate
    /// `until` against the harness's `reports`, answer at once when the word
    /// already holds, else write the `peer_state` row and the in-memory wait.
    async fn handle(&mut self, m: WaitPeer, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let me = ctx.actor_ref().clone();
        self.register_peer_wait(m, Some(me)).await
    }
}

impl Message<PeerWaitDue> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PeerWaitDue, _: &mut Context<Self, Self::Reply>) {
        self.peer_wait_due(m.caller, m.child).await;
    }
}

impl Message<WaitPeerMessage> for Agents {
    type Reply = Result<PeerMessageWaitOutcome, String>;

    async fn handle(
        &mut self,
        m: WaitPeerMessage,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.register_peer_message_wait(m).await
    }
}

impl Message<DropPeerMessageWait> for Agents {
    type Reply = ();

    async fn handle(
        &mut self,
        DropPeerMessageWait(id): DropPeerMessageWait,
        _: &mut Context<Self, Self::Reply>,
    ) {
        self.activity.blocking_waits.remove(&id);
    }
}

impl Message<ReleaseWaitedMessage> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ReleaseWaitedMessage, _: &mut Context<Self, Self::Reply>) {
        if self.claim_consumed_for_call(m.caller, &m.enclosing_call_id, m.exchange_id) {
            self.release_waited_message(m.caller, m.exchange_id).await;
        }
    }
}

impl Message<SettleWaitedCall> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: SettleWaitedCall, _: &mut Context<Self, Self::Reply>) {
        if !m.keep {
            self.expire_blocking_waits("wait cancelled", |w| {
                w.caller == m.caller && w.enclosing_call_id == m.enclosing_call_id
            });
        }
        let Some(ids) = self
            .activity
            .consumed_by_call
            .remove(&(m.caller, m.enclosing_call_id))
        else {
            return;
        };
        if !m.keep {
            for exchange_id in ids {
                self.release_waited_message(m.caller, exchange_id).await;
            }
        }
    }
}

impl Message<GetPeerWord> for Agents {
    type Reply = PeerStateWord;

    async fn handle(
        &mut self,
        GetPeerWord(child): GetPeerWord,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.peer_word(child).await.word
    }
}

#[cfg(test)]
impl Message<BlockingWaitCount> for Agents {
    type Reply = usize;

    async fn handle(
        &mut self,
        _: BlockingWaitCount,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.activity.blocking_waits.len()
    }
}

#[cfg(test)]
impl Message<RegisteredConsumedCount> for Agents {
    type Reply = usize;

    async fn handle(
        &mut self,
        m: RegisteredConsumedCount,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.activity
            .consumed_by_call
            .get(&(m.caller, m.enclosing_call_id))
            .map_or(0, Vec::len)
    }
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use std::sync::Arc;

    use kameo::actor::{ActorRef, Spawn};
    use runtime::TurnId;
    use tokio::sync::mpsc::UnboundedSender;

    use super::*;
    use crate::AgentEvent;
    use crate::acp_child::AcpChild;
    use crate::supervisor::tests::agents_on;
    use crate::supervisor::{Live, LiveActor};

    /// Every `AgentEvent` on the fixture's bus.
    #[derive(kameo::Actor)]
    struct Sink(UnboundedSender<AgentEvent>);

    impl Message<AgentEvent> for Sink {
        type Reply = ();
        async fn handle(&mut self, e: AgentEvent, _: &mut Context<Self, Self::Reply>) {
            let _ = self.0.send(e);
        }
    }

    /// A dialer that never connects: the child actor stays alive and idle.
    #[derive(Debug)]
    struct Offline;

    #[async_trait::async_trait]
    impl acp::Dialer for Offline {
        async fn dial(&self) -> Result<acp::LineDuplex, String> {
            Err("offline".to_owned())
        }
    }

    struct Rig {
        _scratch: crate::TestDir,
        a: Agents,
        parent: SessionId,
        rx: tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
        /// Deliveries drained but not yet asked for: `(from, text)`.
        pending: Vec<(String, String)>,
        _sink: ActorRef<Sink>,
    }

    impl Rig {
        async fn new() -> Self {
            let scratch = crate::test_dir("155-w1");
            let a = agents_on(scratch.path().to_path_buf(), Some("a"), true).await;
            let parent = SessionId::new();
            a.store
                .create_session(parent, "m", None, None, None)
                .await
                .unwrap();
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let sink = Sink::spawn_with_mailbox(Sink(tx), runtime::subscriber_mailbox());
            a.rt.subscribe::<Sink, AgentEvent>(&sink).await;
            Self {
                _scratch: scratch,
                a,
                parent,
                rx,
                pending: Vec::new(),
                _sink: sink,
            }
        }

        /// A child row named `name` under the parent with a live (idle) actor.
        async fn child(&mut self, name: &str) -> (SessionId, ActorRef<AcpChild>) {
            let child = SessionId::new();
            self.a
                .store
                .create_session(child, "m", Some(self.parent), Some(name), None)
                .await
                .unwrap();
            let actor = AcpChild::spawn(AcpChild::new(
                child,
                "omp".into(),
                acp::Transport::Dial(Arc::new(Offline)),
                self.a.rt.data_dir.clone(),
                None,
                None,
                None,
                None,
                None,
                Duration::from_secs(60),
                self.a.store.clone(),
                self.a.rt.clone(),
                Default::default(),
                Vec::new(),
            ));
            self.a.sessions.insert(
                child,
                Live {
                    actor: LiveActor::Acp(actor.clone()),
                    parent: Some((self.parent, name.to_owned())),
                    kind: crate::SessionKind::Chat,
                    direct_owner_turn: None,
                },
            );
            (child, actor)
        }

        async fn wait(
            &mut self,
            to: &str,
            until: &[PeerStateWord],
            timeout_secs: Option<u64>,
        ) -> Result<PeerWaitRegistered, String> {
            self.a
                .register_peer_wait(
                    WaitPeer {
                        session: self.parent,
                        call_id: format!("call-{}", self.a.activity.waits.len() + 1),
                        to: to.to_owned(),
                        until: until.to_vec(),
                        timeout_secs,
                    },
                    None,
                )
                .await
        }

        async fn rows(&self) -> Vec<WaitRow> {
            self.a.store.peer_state_waits(Scope::Here).await.unwrap()
        }

        /// The `<peer_state>` bodies delivered to the parent from `child`, in order.
        async fn wakes(&mut self, child: SessionId) -> Vec<String> {
            // A bus `tell` lands after our own ask round-trips through the sink.
            let _ = self
                ._sink
                .ask(AgentEvent::TitleChanged {
                    session: self.parent,
                    title: String::new(),
                    tags: Vec::new(),
                })
                .await;
            while let Ok(e) = self.rx.try_recv() {
                if let AgentEvent::MessageDelivered {
                    session,
                    from,
                    text,
                    ..
                } = e
                    && session == self.parent
                {
                    self.pending.push((from, text));
                }
            }
            let from = format!("session:{child}");
            let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
                .into_iter()
                .partition(|(f, _)| *f == from);
            self.pending = rest;
            mine.into_iter().map(|(_, t)| t).collect()
        }
    }

    use PeerStateWord::*;

    /// §5.2: `holds: true` registers nothing and writes no row; the
    /// refusals — not a child, an empty or unwaitable `until`, a zero
    /// timeout, idle/done on a harness without `turn_end`.
    #[tokio::test]
    async fn holds_true_registers_nothing_and_bad_calls_are_refused() {
        let mut rig = Rig::new().await;
        let (child, _actor) = rig.child("w1").await;
        let r = rig.wait("w1", &[Done, Idle], None).await.unwrap();
        assert_eq!((r.child, r.state, r.holds), (child, Done, true));
        assert_eq!(r.name, "w1");
        assert!(rig.rows().await.is_empty());
        assert!(rig.a.activity.waits.is_empty());
        let r = rig
            .wait(&format!("session:{child}"), &[Idle], None)
            .await
            .unwrap();
        assert_eq!(
            (r.state, r.holds),
            (Done, true),
            "done is idle with the result delivered"
        );
        assert!(rig.rows().await.is_empty());

        assert_eq!(
            rig.wait("nobody", &[Done], None).await.unwrap_err(),
            "wait_peer: nobody is not one of your children"
        );
        let stranger = SessionId::new();
        rig.a
            .store
            .create_session(stranger, "m", None, Some("w1"), None)
            .await
            .unwrap();
        assert!(
            rig.wait(&format!("session:{stranger}"), &[Done], None)
                .await
                .unwrap_err()
                .ends_with("is not one of your children")
        );
        assert!(
            rig.wait("w1", &[], None)
                .await
                .unwrap_err()
                .contains("non-empty subset")
        );
        assert!(
            rig.wait("w1", &[Running], None)
                .await
                .unwrap_err()
                .contains("non-empty subset")
        );
        assert!(
            rig.wait("w1", &[Done], Some(0))
                .await
                .unwrap_err()
                .contains("timeout_secs")
        );

        // An ACP child of a harness without `turn_end` (unknown command).
        acp::save(
            &rig.a.rt.data_dir,
            &serde_yaml::from_str("mystery:\n  command: mystery-acp\n").unwrap(),
        )
        .unwrap();
        let (c2, _a2) = rig.child("w2").await;
        rig.a.store.set_acp(c2, "mystery", None, &[]).await.unwrap();
        let e = rig.wait("w2", &[Idle], None).await.unwrap_err();
        assert!(e.contains("does not report turn end"), "{e}");
        rig.a.running.insert(c2);
        let r = rig.wait("w2", &[Blocked, Stalled], None).await.unwrap();
        assert_eq!((r.state, r.holds), (Running, false));
    }

    /// §5.3: a registered wait writes the `peer_state` row and the caller is
    /// woken with `done` after the child's result is handed off.
    #[tokio::test]
    async fn done_wakes_the_caller_after_hand_off() {
        let mut rig = Rig::new().await;
        let (child, _actor) = rig.child("w1").await;
        rig.a.running.insert(child);
        let r = rig.wait("w1", &[Done], None).await.unwrap();
        assert_eq!((r.state, r.holds), (Running, false));
        let rows = rig.rows().await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            (
                rows[0].session,
                rows[0].kind,
                rows[0].target.as_str(),
                rows[0].deadline
            ),
            (
                rig.parent,
                WaitKind::PeerState,
                child.to_string().as_str(),
                None
            )
        );
        assert_eq!(rows[0].payload["until"], json!(["done"]));
        assert_eq!(rows[0].payload["name"], "w1");
        assert!(rig.a.activity.waits.contains_key(&(rig.parent, child)));

        // Still running: a transition that changes nothing settles nothing.
        rig.a.check_peer_waits(child).await;
        assert_eq!(rig.rows().await.len(), 1);

        let turn = TurnId::new();
        rig.a.turn_text.insert((child, turn), "final".into());
        rig.a.turn_finished(child, turn, "end_turn").await;
        let wakes = rig.wakes(child).await;
        let done = wakes
            .iter()
            .find(|t| t.starts_with("w1 is done"))
            .unwrap_or_else(|| panic!("no done wake: {wakes:?}"));
        assert_eq!(
            done,
            "w1 is done: its result was delivered to you and nothing is queued for it."
        );
        assert!(rig.rows().await.is_empty());
        assert!(rig.a.activity.waits.is_empty());
    }

    /// §5.2 pinning and §5.3 `not_running`: a second child under the same
    /// name never satisfies the wait; the pinned actor stopping settles it
    /// as `not_running`.
    #[tokio::test]
    async fn pinned_wait_ends_not_running_when_the_actor_stops() {
        let mut rig = Rig::new().await;
        let (first, actor) = rig.child("w1").await;
        rig.a.running.insert(first);
        let r = rig.wait("w1", &[Done], None).await.unwrap();
        assert_eq!((r.child, r.holds), (first, false));

        // The replacement: same name, idle and done; nothing for it is registered.
        rig.a.sessions.remove(&first);
        let (second, _a2) = rig.child("w1").await;
        rig.a.check_peer_waits(second).await;
        assert_eq!(rig.rows().await.len(), 1, "the first wait is untouched");
        assert!(rig.wakes(second).await.is_empty());

        actor.kill();
        actor.wait_for_shutdown().await;
        rig.a.check_peer_waits(first).await;
        let wakes = rig.wakes(first).await;
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(
            wakes[0].starts_with("w1 is gone: it has no live actor"),
            "{}",
            wakes[0]
        );
        assert!(rig.rows().await.is_empty());
        assert!(rig.a.activity.waits.is_empty());
    }

    /// H1: the boot pass losing a child (`<child_lost>`) settles a wait on it
    /// as `not_running` in the same step; no transition is needed.
    #[tokio::test]
    async fn lost_child_settles_its_wait_at_once() {
        let mut rig = Rig::new().await;
        let (child, actor) = rig.child("w1").await;
        rig.a.running.insert(child);
        rig.wait("w1", &[Done], None).await.unwrap();
        actor.kill();
        actor.wait_for_shutdown().await;

        let mut boot = crate::supervisor::acp_resume::Boot::for_tests();
        rig.a
            .lose(
                &mut boot,
                Some(rig.parent),
                child,
                "w1".into(),
                "its cwd is gone".into(),
            )
            .await;
        let wakes = rig.wakes(child).await;
        assert_eq!(wakes.len(), 2, "{wakes:?}");
        assert!(wakes[0].contains("was not respawned"), "{}", wakes[0]);
        assert!(wakes[1].starts_with("w1 is gone:"), "{}", wakes[1]);
        assert!(rig.rows().await.is_empty());
        assert!(rig.a.activity.waits.is_empty());
    }

    /// §5.3: the deadline settles `timeout` and clears the row; a due tell
    /// for a wait already gone does nothing.
    #[tokio::test]
    async fn timeout_settles_and_clears_the_row() {
        let mut rig = Rig::new().await;
        let (child, _actor) = rig.child("w1").await;
        rig.a.running.insert(child);
        rig.wait("w1", &[Done], Some(30)).await.unwrap();
        let rows = rig.rows().await;
        assert!(rows[0].deadline.is_some());
        let key = (rig.parent, child);
        // Not due yet.
        rig.a.peer_wait_due(rig.parent, child).await;
        assert_eq!(rig.rows().await.len(), 1);
        // Move the clock: registered 30 s ago, due now.
        let now = Instant::now();
        let w = rig.a.activity.waits.get_mut(&key).unwrap();
        w.deadline = Some(now);
        w.since = now - Duration::from_secs(30);
        rig.a.peer_wait_due(rig.parent, child).await;
        let wakes = rig.wakes(child).await;
        assert_eq!(wakes, ["w1 is still running after 30 s."]);
        assert!(rig.rows().await.is_empty());
        assert!(rig.a.activity.waits.is_empty());
        rig.a.peer_wait_due(rig.parent, child).await;
        assert!(rig.wakes(child).await.is_empty());
    }

    /// §5.4 boot: a row on a respawn candidate is re-armed; a past deadline
    /// settles `timeout`; a missing child, or one that is no candidate,
    /// settles `not_running`.
    #[tokio::test]
    async fn boot_rearms_and_settles_rows() {
        let mut rig = Rig::new().await;
        let parent = rig.parent;
        let now = Utc::now();
        let row = |child: SessionId, call: &str, deadline: Option<chrono::DateTime<Utc>>| WaitRow {
            session: parent,
            tool_call_id: call.to_owned(),
            kind: WaitKind::PeerState,
            target: child.to_string(),
            deadline,
            payload: json!({
                "until": ["done"],
                "name": call,
                "since_ms": (now - chrono::Duration::seconds(70)).timestamp_millis(),
            }),
        };
        // Candidates: a `child_result` row still targets them (no actor at boot).
        let (open, timed, gone, idle) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );
        for (c, name) in [(open, "open"), (timed, "timed"), (idle, "idle")] {
            rig.a
                .store
                .create_session(c, "m", Some(parent), Some(name), None)
                .await
                .unwrap();
        }
        for (c, call) in [(open, "spawn-open"), (timed, "spawn-timed")] {
            super::super::child_waits::child_spawned(&mut rig.a, parent, c, call, None).await;
        }
        for r in [
            row(open, "open", None),
            row(timed, "timed", Some(now - chrono::Duration::seconds(10))),
            row(gone, "gone", None),
            row(idle, "idle", Some(now + chrono::Duration::hours(1))),
        ] {
            rig.a.store.wait_put(&r).await.unwrap();
        }
        assert_eq!(rig.rows().await.len(), 4);

        rig.a.rebuild_peer_waits().await;

        let rows = rig.rows().await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].tool_call_id, "open");
        let w = &rig.a.activity.waits[&(parent, open)];
        assert_eq!(
            (w.call_id.as_str(), w.name.as_str(), w.deadline),
            ("open", "open", None)
        );
        assert_eq!(w.until, [Done]);
        assert!(
            w.since.elapsed() >= Duration::from_secs(69),
            "since restored from the row"
        );
        assert_eq!(rig.a.activity.waits.len(), 1);

        assert_eq!(
            rig.wakes(timed).await,
            ["timed was still running after 60 s (the engine restarted meanwhile)."]
        );
        assert_eq!(
            rig.wakes(gone).await,
            ["gone is gone: its session no longer exists."]
        );
        assert_eq!(
            rig.wakes(idle).await,
            ["idle is gone: it was not running when the engine restarted."]
        );
        assert!(rig.wakes(open).await.is_empty());
    }

    /// §4.2: a stall records the episode, wakes the parent once with
    /// `<child_stalled>`, shows in `stalled_secs`, and settles a `stalled`
    /// wait; the all-clear removes it. A root ACP session wakes nobody.
    #[tokio::test]
    async fn child_stalled_wakes_the_parent_and_settles_waits() {
        let mut rig = Rig::new().await;
        let (child, _actor) = rig.child("w1").await;
        rig.a.running.insert(child);
        rig.wait("w1", &[Stalled], None).await.unwrap();
        rig.a
            .child_stalled(ChildStalled {
                child,
                stall: Some(crate::activity::Stall {
                    phase: StallPhase::Silent,
                    quiet_secs: 184,
                    last: "shell: cargo check".into(),
                }),
            })
            .await;
        assert_eq!(rig.a.activity.stalled_secs(child, Instant::now()), Some(0));
        let wakes = rig.wakes(child).await;
        assert_eq!(wakes.len(), 2, "{wakes:?}");
        assert!(
            wakes[0].starts_with(
                "w1 has sent no session update for 184 s and no tool call is in progress."
            ),
            "{}",
            wakes[0]
        );
        assert!(
            wakes[1].starts_with("w1 is stalled: no session update for 0 s"),
            "{}",
            wakes[1]
        );
        assert!(rig.rows().await.is_empty());

        rig.a
            .child_stalled(ChildStalled { child, stall: None })
            .await;
        assert_eq!(rig.a.activity.stalled_secs(child, Instant::now()), None);

        // A root ACP session: recorded, nobody woken.
        rig.a.sessions.get_mut(&child).unwrap().parent = None;
        rig.a
            .child_stalled(ChildStalled {
                child,
                stall: Some(crate::activity::Stall {
                    phase: StallPhase::NoFirstUpdate,
                    quiet_secs: 60,
                    last: String::new(),
                }),
            })
            .await;
        assert!(rig.a.activity.stalls.contains_key(&child));
        assert!(rig.wakes(child).await.is_empty());
    }

    fn blocking_cx(dir: &std::path::Path, session: SessionId, call_id: &str) -> tools::ToolCx {
        tools::ToolCx {
            session,
            call_id: call_id.to_owned(),
            quiet: false,
            resources: tools::SessionResources::durable_arc(dir),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        }
    }

    /// Spawn a real `Agents` actor with parent + live running child `"w1"`,
    /// returning `(scratch, agents, store, rt, parent, child, child_actor)`.
    async fn blocking_rig(
        running: bool,
    ) -> (
        crate::TestDir,
        ActorRef<Agents>,
        crate::store::Store,
        runtime::Runtime,
        SessionId,
        SessionId,
        ActorRef<AcpChild>,
    ) {
        let scratch = crate::test_dir("wait-peer-block");
        let mut a = agents_on(scratch.path().to_path_buf(), Some("a"), true).await;
        let parent = SessionId::new();
        a.store
            .create_session(parent, "m", None, None, None)
            .await
            .unwrap();
        let child = SessionId::new();
        a.store
            .create_session(child, "m", Some(parent), Some("w1"), None)
            .await
            .unwrap();
        let actor = AcpChild::spawn(AcpChild::new(
            child,
            "omp".into(),
            acp::Transport::Dial(Arc::new(Offline)),
            a.rt.data_dir.clone(),
            None,
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            a.store.clone(),
            a.rt.clone(),
            Default::default(),
            Vec::new(),
        ));
        a.sessions.insert(
            child,
            Live {
                actor: LiveActor::Acp(actor.clone()),
                parent: Some((parent, "w1".into())),
                kind: crate::SessionKind::Chat,
                direct_owner_turn: None,
            },
        );
        if running {
            a.running.insert(child);
        }
        a.mirror(child).await;
        let store = a.store.clone();
        let rt = a.rt.clone();
        let agents = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        (scratch, agents, store, rt, parent, child, actor)
    }

    /// (a) `wait_peer(to, until=["final"])` blocks until the child's turn-final
    /// message arrives, returns its text and id, consumes it directly (no
    /// duplicate `<message>`), and works even on a harness without `turn_end`.
    #[tokio::test]
    async fn blocking_wait_peer_returns_on_child_final_message() {
        let (scratch, agents, store, rt, parent, child, _actor) = blocking_rig(true).await;
        // Mark child as a harness that does NOT report turn_end (`until=["done"]`
        // would be refused, whereas `until=["final"]` still works).
        acp::save(
            &rt.data_dir,
            &serde_yaml::from_str("mystery:\n  command: mystery-acp\n").unwrap(),
        )
        .unwrap();
        store.set_acp(child, "mystery", None, &[]).await.unwrap();

        let agents_wait = agents.clone();
        let dir = scratch.path().to_path_buf();
        let mut handle = tokio::spawn(async move {
            crate::peers::call_wait_peer(
                &agents_wait,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec!["final".into()],
                    timeout_secs: Some(5),
                },
                blocking_cx(&dir, parent, "c-final"),
            )
            .await
            .unwrap()
        });

        // Give the waiter a moment to register; verify it is actually blocking.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !handle.is_finished(),
            "wait_peer should block until final arrives"
        );

        // Child finishes its turn and delivers its final message.
        let turn = TurnId::new();
        agents
            .ask(crate::communication::PeerTurnFinished {
                session: child,
                turn,
                scope: None,
                text: "final answer 42".into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .ask(AgentEvent::TurnFinished {
                session: child,
                turn,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();

        let out = tokio::time::timeout(Duration::from_secs(2), &mut handle)
            .await
            .expect("wait_peer should return promptly after child finishes")
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let s = out.structured.expect("structured output");
        assert_eq!(s["state"], "final");
        assert_eq!(s["child"], child.to_string());
        assert_eq!(s["name"], "w1");
        assert_eq!(s["text"], "final answer 42");
        let msg_id: Uuid = s["id"].as_str().unwrap().parse().unwrap();

        // Direct consumption: durable exchange is `consumed` (no pending intake
        // left to wake the parent with a duplicate `<message>`).
        let receipt = store.exchange_receipt(msg_id).await.unwrap().unwrap();
        assert_eq!(receipt.state, PeerMessageState::Consumed);
        assert!(
            store
                .pending_exchanges(parent, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// (b) `wait_peer(to, until=["replied:<id>"])` returns on a matching reply
    /// from `to`, ignores non-matching replies/messages, and consumes the reply
    /// directly without double delivery.
    #[tokio::test]
    async fn blocking_wait_peer_returns_on_matching_reply_and_ignores_non_matching() {
        let (scratch, agents, store, _rt, parent, child, _actor) = blocking_rig(true).await;
        let from_parent = format!("session:{parent}");
        let to_child = format!("session:{child}");
        // Record two open requests from parent -> child in the durable store so
        // the offline test ACP dialer does not asynchronously fail them while
        // the test exercises `Deliver` for child -> parent replies.
        let m1 = store
            .accept_exchange(&crate::store::communication::AcceptExchange {
                sender: &from_parent,
                recipient: &to_child,
                sender_session: Some(parent),
                recipient_session: Some(child),
                request_id: Some("req-b-1"),
                reply_to: None,
                request_scope: None,
                generation: 1,
                body: "question 1",
            })
            .await
            .unwrap();
        let m2 = store
            .accept_exchange(&crate::store::communication::AcceptExchange {
                sender: &from_parent,
                recipient: &to_child,
                sender_session: Some(parent),
                recipient_session: Some(child),
                request_id: Some("req-b-2"),
                reply_to: None,
                request_scope: None,
                generation: 1,
                body: "question 2",
            })
            .await
            .unwrap();
        let deliver = |from: SessionId, to: SessionId, text: &str, reply_to: Option<Uuid>| {
            crate::supervisor::Deliver {
                from,
                to: format!("session:{to}"),
                text: text.into(),
                await_reply: false,
                reply_to,
                request_id: None,
                admitted: tokio_util::sync::CancellationToken::new(),
            }
        };

        let agents_wait = agents.clone();
        let dir = scratch.path().to_path_buf();
        let target_id = m1.id;
        let mut handle = tokio::spawn(async move {
            crate::peers::call_wait_peer(
                &agents_wait,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec![format!("replied:{target_id}")],
                    timeout_secs: Some(5),
                },
                blocking_cx(&dir, parent, "c-reply"),
            )
            .await
            .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!handle.is_finished(), "wait_peer should block before reply");

        // Send a non-matching reply (to m2) and an uncorrelated message.
        agents
            .ask(deliver(child, parent, "answer to m2", Some(m2.id)))
            .await
            .unwrap();
        agents
            .ask(deliver(child, parent, "unrelated ping", None))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            !handle.is_finished(),
            "non-matching reply and uncorrelated message must be ignored"
        );

        // Now send the matching reply (reply_to = m1.id).
        let reply_del = agents
            .ask(deliver(child, parent, "answer to m1", Some(m1.id)))
            .await
            .unwrap();
        assert_eq!(reply_del.receipt.state, PeerMessageState::Consumed);

        let out = tokio::time::timeout(Duration::from_secs(2), &mut handle)
            .await
            .expect("wait_peer should return promptly on matching reply")
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let s = out.structured.expect("structured output");
        assert_eq!(s["state"], "replied");
        assert_eq!(s["reply_to"], m1.id.to_string());
        assert_eq!(s["id"], reply_del.receipt.id.to_string());
        assert_eq!(s["text"], "answer to m1");
        assert_eq!(s["child"], child.to_string());
        assert_eq!(s["name"], "w1");

        // The reply exchange was consumed directly (no double delivery).
        let rec = store
            .exchange_receipt(reply_del.receipt.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rec.state, PeerMessageState::Consumed);
    }

    /// (c) On timeout, `wait_peer` returns a structured `{"state":"timeout",
    /// "waited_secs":N,"timeout_secs":M,"child_state":...}` result cleanly and
    /// clamps `timeout_secs > 3600` to 3600.
    #[tokio::test]
    async fn blocking_wait_peer_timeout_returns_structured_result() {
        let (scratch, agents, _store, _rt, parent, child, _actor) = blocking_rig(true).await;
        let out = crate::peers::call_wait_peer(
            &agents,
            crate::peers::WaitPeerArgs {
                to: "w1".into(),
                until: vec!["final".into()],
                timeout_secs: Some(1),
            },
            blocking_cx(scratch.path(), parent, "c-timeout"),
        )
        .await
        .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let s = out.structured.expect("structured timeout result");
        assert_eq!(s["state"], "timeout");
        assert_eq!(s["child"], child.to_string());
        assert_eq!(s["name"], "w1");
        assert!(s["waited_secs"].as_u64().unwrap() >= 1, "{s}");
        assert_eq!(s["timeout_secs"], 1);
        assert_eq!(s["clamped"], false);
        assert_eq!(s["child_state"], "running");
        assert_eq!(agents.ask(BlockingWaitCount).await.unwrap(), 0);
    }

    /// Clamping check end-to-end with a paused tokio clock: `timeout_secs: 9999`
    /// is clamped to `3600` (still waiting at 3599 s, times out cleanly at 3600 s
    /// with `child_state`).
    #[tokio::test]
    async fn blocking_wait_peer_clamps_timeout_above_3600_secs() {
        let (scratch, agents, _store, _rt, parent, child, _actor) = blocking_rig(true).await;
        let agents_wait = agents.clone();
        let dir = scratch.path().to_path_buf();
        let mut handle = tokio::spawn(async move {
            crate::peers::call_wait_peer(
                &agents_wait,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec!["final".into()],
                    timeout_secs: Some(9999),
                },
                blocking_cx(&dir, parent, "c-clamp"),
            )
            .await
            .unwrap()
        });

        // Wait on real time until `WaitPeerMessage` has finished its SQLite
        // pre-checks, registered the waiter, and armed the 3600s timer.
        let reg_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while agents.ask(BlockingWaitCount).await.unwrap() < 1 {
            assert!(
                tokio::time::Instant::now() < reg_deadline,
                "timed out waiting for clamped wait_peer to register"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!handle.is_finished());

        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(3599)).await;
        tokio::task::yield_now().await;
        assert!(
            !handle.is_finished(),
            "clamped 3600s wait must not time out before 3600s"
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        tokio::time::resume();

        let out = tokio::time::timeout(Duration::from_secs(2), &mut handle)
            .await
            .expect("clamped 3600s wait should resolve right after 3600s")
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let s = out.structured.expect("structured timeout result");
        assert_eq!(s["state"], "timeout");
        assert_eq!(s["child"], child.to_string());
        assert_eq!(s["timeout_secs"], 3600);
        assert_eq!(s["clamped"], true);
        assert!(s["waited_secs"].as_u64().unwrap() >= 3600, "{s}");
        assert_eq!(s["child_state"], "running");
        assert_eq!(agents.ask(BlockingWaitCount).await.unwrap(), 0);
    }

    /// (e) A final message or reply that arrived BEFORE `wait_peer` is called
    /// returns immediately (claiming an `accepted` row directly so it is not
    /// double-delivered); an already-finished or gone child also returns at once.
    #[tokio::test]
    async fn blocking_wait_peer_returns_immediately_when_already_arrived_or_gone() {
        // 1. Final message already arrived as `accepted` before wait_peer.
        let (scratch, agents, store, _rt, parent, child, _actor) = blocking_rig(true).await;
        let from_key = format!("session:{child}");
        let to_key = format!("session:{parent}");
        let pre_final = store
            .accept_exchange(&crate::store::communication::AcceptExchange {
                sender: &from_key,
                recipient: &to_key,
                sender_session: Some(child),
                recipient_session: Some(parent),
                request_id: Some("result:pre-turn"),
                reply_to: None,
                request_scope: None,
                generation: 1,
                body: "arrived early",
            })
            .await
            .unwrap();
        assert_eq!(pre_final.state, PeerMessageState::Accepted);

        let out = crate::peers::call_wait_peer(
            &agents,
            crate::peers::WaitPeerArgs {
                to: "w1".into(),
                until: vec!["final".into()],
                timeout_secs: Some(30),
            },
            blocking_cx(scratch.path(), parent, "c-pre-final"),
        )
        .await
        .unwrap();
        let s = out.structured.expect("structured");
        assert_eq!(s["state"], "final");
        assert_eq!(s["id"], pre_final.id.to_string());
        assert_eq!(s["text"], "arrived early");
        assert_eq!(s["already_arrived"], true);
        // Claimed directly so a later steer drain drops it as already settled.
        assert_eq!(
            store
                .exchange_receipt(pre_final.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            PeerMessageState::Consumed
        );

        // 2. Reply already arrived as `accepted` before wait_peer.
        let orig = store
            .accept_exchange(&crate::store::communication::AcceptExchange {
                sender: &to_key,
                recipient: &from_key,
                sender_session: Some(parent),
                recipient_session: Some(child),
                request_id: Some("req-pre"),
                reply_to: None,
                request_scope: None,
                generation: 1,
                body: "ping",
            })
            .await
            .unwrap();
        let pre_reply = store
            .accept_exchange(&crate::store::communication::AcceptExchange {
                sender: &from_key,
                recipient: &to_key,
                sender_session: Some(child),
                recipient_session: Some(parent),
                request_id: Some("rep-pre"),
                reply_to: Some(orig.id),
                request_scope: None,
                generation: 1,
                body: "pong early",
            })
            .await
            .unwrap();
        assert_eq!(pre_reply.state, PeerMessageState::Accepted);

        let out = crate::peers::call_wait_peer(
            &agents,
            crate::peers::WaitPeerArgs {
                to: "w1".into(),
                until: vec![format!("replied:{}", orig.id)],
                timeout_secs: Some(30),
            },
            blocking_cx(scratch.path(), parent, "c-pre-reply"),
        )
        .await
        .unwrap();
        let s = out.structured.expect("structured");
        assert_eq!(s["state"], "replied");
        assert_eq!(s["id"], pre_reply.id.to_string());
        assert_eq!(s["reply_to"], orig.id.to_string());
        assert_eq!(s["text"], "pong early");
        assert_eq!(s["already_arrived"], true);
        assert_eq!(
            store
                .exchange_receipt(pre_reply.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            PeerMessageState::Consumed
        );

        // 3. Child already finished and idle (no turn in flight, no result).
        let (scratch2, agents2, _store2, _rt2, parent2, child2, actor2) = blocking_rig(false).await;
        let out = crate::peers::call_wait_peer(
            &agents2,
            crate::peers::WaitPeerArgs {
                to: "w1".into(),
                until: vec!["final".into()],
                timeout_secs: Some(30),
            },
            blocking_cx(scratch2.path(), parent2, "c-idle"),
        )
        .await
        .unwrap();
        let s = out.structured.expect("structured");
        assert_eq!(s["state"], "not_running");
        assert_eq!(s["child"], child2.to_string());
        assert_eq!(s["child_state"], "done");

        // 4. Child already gone (actor dead, no result).
        actor2.kill();
        actor2.wait_for_shutdown().await;
        let out = crate::peers::call_wait_peer(
            &agents2,
            crate::peers::WaitPeerArgs {
                to: "w1".into(),
                until: vec!["final".into()],
                timeout_secs: Some(30),
            },
            blocking_cx(scratch2.path(), parent2, "c-gone"),
        )
        .await
        .unwrap();
        let s = out.structured.expect("structured");
        assert_eq!(s["state"], "not_running");
        assert_eq!(s["child_state"], "not_running");
    }

    /// (d) Zero provider calls while waiting: a real parent session invokes
    /// `wait_peer(to="kid", until=["final"])` inside a turn against a fake
    /// wiremock provider; the provider call count for the waiting session is
    /// unchanged while `wait_peer` blocks, and once the child delivers its
    /// final message the parent receives it in-turn with no duplicate wake.
    #[test]
    fn blocking_wait_peer_makes_zero_provider_calls_while_waiting() {
        crate::with_test_registry(async {
            use std::sync::atomic::{AtomicUsize, Ordering};
            use wiremock::matchers::{method, path};
            use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

            struct FakeProvider {
                parent_key: String,
                session_calls: Arc<AtomicUsize>,
                total_calls: Arc<AtomicUsize>,
                wait_called: Arc<tokio::sync::Notify>,
                seen_tool_result: Arc<parking_lot::Mutex<Option<String>>>,
                bodies: Arc<parking_lot::Mutex<Vec<serde_json::Value>>>,
            }

            impl Respond for FakeProvider {
                fn respond(&self, req: &Request) -> ResponseTemplate {
                    self.total_calls.fetch_add(1, Ordering::SeqCst);
                    let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                    let is_main_turn = body["prompt_cache_key"].as_str()
                        == Some(self.parent_key.as_str())
                        && body["tools"].as_array().is_some_and(|t| !t.is_empty());
                    self.bodies.lock().push(body.clone());
                    let chunk = |choices: serde_json::Value| json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": choices});
                    if !is_main_turn {
                        // Background auxiliary mini-turns (e.g. title / harvest after TurnFinished).
                        let sse = format!(
                            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            chunk(
                                json!([{"index": 0, "delta": {"role": "assistant", "content": "ok"}, "finish_reason": null}])
                            ),
                            chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                            json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                            "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}}),
                        );
                        return ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream");
                    }
                    let n = self.session_calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        self.wait_called.notify_one();
                        let args = json!({
                            "to": "kid",
                            "until": ["final"],
                            "timeout_secs": 5
                        });
                        let sse = format!(
                            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            chunk(json!([{
                                "index": 0,
                                "delta": {
                                    "role": "assistant",
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": "call_wait_1",
                                        "type": "function",
                                        "function": {"name": "wait_peer", "arguments": args.to_string()}
                                    }]
                                },
                                "finish_reason": null
                            }])),
                            chunk(
                                json!([{"index": 0, "delta": {}, "finish_reason": "tool_calls"}])
                            ),
                            json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}}),
                        );
                        ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                    } else {
                        if let Some(msgs) = body["messages"].as_array()
                            && let Some(tool_msg) = msgs.iter().rev().find(|m| m["role"] == "tool")
                        {
                            *self.seen_tool_result.lock() =
                                tool_msg["content"].as_str().map(str::to_owned);
                        }
                        let sse = format!(
                            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            chunk(
                                json!([{"index": 0, "delta": {"role": "assistant", "content": "Got it."}, "finish_reason": null}])
                            ),
                            chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                            json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                            "usage": {"prompt_tokens": 20, "completion_tokens": 3, "total_tokens": 23}}),
                        );
                        ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                    }
                }
            }

            crate::loop_::advisor_tests::clear_stale::<Agents>(AGENT_ACTOR);
            let reg_scratch = crate::test_dir("wait-peer-reg");
            let reg_rt =
                runtime::Runtime::new(figment::Figment::new(), reg_scratch.path().to_path_buf());
            tools::registry::start(&reg_rt).await.unwrap();
            let reg = ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
                .unwrap()
                .unwrap();
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(crate::peers::WaitPeerTool)))
                .await;

            let parent = SessionId::new();
            let session_calls = Arc::new(AtomicUsize::new(0));
            let total_calls = Arc::new(AtomicUsize::new(0));
            let wait_called = Arc::new(tokio::sync::Notify::new());
            let seen_tool_result = Arc::new(parking_lot::Mutex::new(None));
            let bodies = Arc::new(parking_lot::Mutex::new(Vec::new()));
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/chat/completions"))
                .respond_with(FakeProvider {
                    parent_key: parent.to_string(),
                    session_calls: session_calls.clone(),
                    total_calls: total_calls.clone(),
                    wait_called: wait_called.clone(),
                    seen_tool_result: seen_tool_result.clone(),
                    bodies: bodies.clone(),
                })
                .mount(&server)
                .await;

            let scratch = crate::test_dir("wait-peer-e2e");
            let mut a = agents_on(scratch.path().to_path_buf(), None, true).await;
            a.set_test_keyed(|p| p == "fake");
            a.test_auth()
                .gateways
                .write()
                .unwrap_or_else(|p| p.into_inner())
                .insert(
                    "fake".into(),
                    crate::providers::Gateway {
                        base_url: format!("{}/v1/", server.uri()),
                        key: "k".into(),
                        runtime: None,
                        protocol: None,
                    },
                );
            a.store
                .create_session(parent, "fake/m", None, None, None)
                .await
                .unwrap();
            let child = SessionId::new();
            a.store
                .create_session(child, "fake/m", Some(parent), Some("kid"), None)
                .await
                .unwrap();
            let child_actor = AcpChild::spawn(AcpChild::new(
                child,
                "omp".into(),
                acp::Transport::Dial(Arc::new(Offline)),
                a.rt.data_dir.clone(),
                None,
                None,
                None,
                None,
                None,
                Duration::from_secs(60),
                a.store.clone(),
                a.rt.clone(),
                Default::default(),
                Vec::new(),
            ));
            a.sessions.insert(
                child,
                Live {
                    actor: LiveActor::Acp(child_actor),
                    parent: Some((parent, "kid".into())),
                    kind: crate::SessionKind::Chat,
                    direct_owner_turn: None,
                },
            );
            a.running.insert(child);
            a.mirror(child).await;

            let rt = a.rt.clone();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let sink = Sink::spawn_with_mailbox(Sink(tx), runtime::subscriber_mailbox());
            rt.subscribe::<Sink, AgentEvent>(&sink).await;

            let agents = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());
            agents.register(AGENT_ACTOR).unwrap();
            rt.subscribe::<Agents, AgentEvent>(&agents).await;

            // Kick off the parent's turn.
            agents
                .ask(crate::SendInput {
                    session: Some(parent),
                    text: "Wait for kid".into(),
                    files: Vec::new(),
                    delivery: crate::Delivery::default(),
                    id: None,
                    channel: None,
                    origin: Some(crate::InputOrigin::User),
                })
                .await
                .unwrap();

            // Wait until the parent's first provider call has returned the `wait_peer`
            // tool call and `wait_peer` has entered its blocking wait.
            tokio::time::timeout(Duration::from_secs(5), wait_called.notified())
                .await
                .expect("provider should receive first request");
            tokio::time::sleep(Duration::from_millis(120)).await;

            let calls_before = session_calls.load(Ordering::SeqCst);
            let total_before = total_calls.load(Ordering::SeqCst);
            assert_eq!(
                calls_before, 1,
                "parent should have made exactly 1 provider call"
            );

            // Wait while `wait_peer` is blocking: zero additional provider calls!
            tokio::time::sleep(Duration::from_millis(300)).await;
            let calls_after_wait = session_calls.load(Ordering::SeqCst);
            let total_after_wait = total_calls.load(Ordering::SeqCst);
            assert_eq!(
                calls_before, calls_after_wait,
                "zero provider calls for the waiting session may occur while wait_peer is blocking"
            );
            assert_eq!(
                total_before, total_after_wait,
                "zero total provider calls may occur while wait_peer is blocking"
            );

            // Now child finishes its turn and delivers its final message.
            let child_turn = TurnId::new();
            agents
                .ask(crate::communication::PeerTurnFinished {
                    session: child,
                    turn: child_turn,
                    scope: None,
                    text: "child result 99".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn: child_turn,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            // Wait for the parent's turn to finish.
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(ev) = rx.recv().await {
                    if matches!(ev, AgentEvent::TurnFinished { session, .. } if session == parent) {
                        break;
                    }
                }
            })
            .await
            .expect("parent turn should finish after child result arrives");

            assert_eq!(
                session_calls.load(Ordering::SeqCst),
                2,
                "parent should make exactly 1 follow-up provider call with wait_peer's output"
            );
            let tool_res = seen_tool_result
                .lock()
                .clone()
                .expect("tool result sent to provider");
            assert!(tool_res.contains("child result 99"), "{tool_res}");

            // Confirm no duplicate `<message>` wakes the parent for a 3rd main-turn call
            // or a second TurnFinished event.
            tokio::time::sleep(Duration::from_millis(150)).await;
            let mut extra_parent_turns = 0usize;
            while let Ok(ev) = rx.try_recv() {
                if matches!(ev, AgentEvent::TurnFinished { session, .. } if session == parent) {
                    extra_parent_turns += 1;
                }
            }
            assert_eq!(
                extra_parent_turns, 0,
                "no second parent turn should be opened by a duplicate <message>"
            );
            assert_eq!(
                session_calls.load(Ordering::SeqCst),
                2,
                "no duplicate <message> should trigger an extra turn call on the waiting session"
            );
            assert!(
                !bodies.lock().iter().any(|b| {
                    b["messages"].as_array().is_some_and(|msgs| {
                        msgs.iter().any(|m| {
                            m["role"] == "user"
                                && m["content"]
                                    .as_str()
                                    .is_some_and(|c| c.contains("<message from="))
                        })
                    })
                }),
                "child final result must not also be delivered as a <message>"
            );

            agents.kill();
            agents.wait_for_shutdown().await;
        });
    }

    /// Poll a pinned `call_wait_peer` future until `Agents.activity.blocking_waits`
    /// reaches `expected` entries, and then poll once more so `call_wait_peer`
    /// has moved past `agents.ask(WaitPeerMessage)` into its `select!` guard.
    /// Because `fut` is NOT spawned on an independent task, the caller controls
    /// the exact next poll after delivering messages, cancelling, or advancing
    /// the clock.
    async fn poll_until_blocking_waits(
        agents: &ActorRef<Agents>,
        fut: &mut std::pin::Pin<
            Box<dyn std::future::Future<Output = anyhow::Result<tools::ToolOutput>> + Send>,
        >,
        expected: usize,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if agents.ask(BlockingWaitCount).await.unwrap() >= expected {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for blocking_waits to reach {expected}"
            );
            tokio::select! {
                biased;
                res = fut.as_mut() => {
                    panic!("wait_peer finished unexpectedly while waiting for registration: {res:?}");
                }
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
        // `WaitPeerMessage` already replied (FIFO mailbox before `BlockingWaitCount`);
        // poll `fut` once more so it constructs `BlockingWaitGuard`, arms `sleep`,
        // and suspends inside `select!`.
        tokio::select! {
            biased;
            res = fut.as_mut() => {
                panic!("wait_peer finished unexpectedly right after registration: {res:?}");
            }
            () = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
    }

    /// Assert that `exchange_id` is NOT stranded in direct-`consumed` limbo
    /// (`state = consumed, history_seq IS NULL`): within a short grace window it
    /// must either be `accepted` in `pending_exchanges(parent)` OR delivered as
    /// a `<message>` into `parent`'s history (`consumed_exchanges(parent)` has a
    /// `history_seq` row and `store.messages(parent)` contains `expected_text`).
    async fn assert_exchange_released(
        store: &crate::store::Store,
        parent: SessionId,
        exchange_id: Uuid,
        expected_text: &str,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let pending = store.pending_exchanges(parent, 20).await.unwrap();
            if pending.iter().any(|r| r.receipt.id == exchange_id) {
                return;
            }
            let consumed = store.consumed_exchanges(parent).await.unwrap();
            if consumed.iter().any(|(_, r)| r.receipt.id == exchange_id) {
                let msgs = store.messages(parent).await.unwrap();
                let found = msgs.iter().any(|(_, m)| {
                    let s = format!("{m:?}");
                    s.contains("<message ") && s.contains(expected_text)
                });
                assert!(
                    found,
                    "exchange {exchange_id} had history_seq set but parent history did not contain `<message>` with `{expected_text}`"
                );
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                let receipt = store.exchange_receipt(exchange_id).await.unwrap();
                panic!(
                    "exchange {exchange_id} was lost (neither pending nor delivered to parent history): receipt={receipt:?}"
                );
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    /// Blocking-fix test (M9): deliver the child's final while `wait_peer` is
    /// suspended, then cancel `cx.cancel` BEFORE `wait_peer` reads `rx`. The
    /// biased cancel arm must drain `rx` and send `ReleaseWaitedMessage`, so the
    /// exchange is flipped back to `accepted` / delivered to the parent as
    /// `<message>` and never lost unread.
    #[tokio::test]
    async fn blocking_wait_peer_cancel_after_delivery_releases_message_and_clears_wait() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let (scratch, agents, store, _rt, parent, child, _actor) = blocking_rig(true).await;
            let cx = blocking_cx(scratch.path(), parent, "c-cancel-after-delivery");
            let cancel = cx.cancel.clone();
            let agents_wait = agents.clone();
            let mut fut: std::pin::Pin<
                Box<dyn std::future::Future<Output = anyhow::Result<tools::ToolOutput>> + Send>,
            > = Box::pin(async move {
                crate::peers::call_wait_peer(
                    &agents_wait,
                    crate::peers::WaitPeerArgs {
                        to: "w1".into(),
                        until: vec!["final".into()],
                        timeout_secs: Some(30),
                    },
                    cx,
                )
                .await
            });

            poll_until_blocking_waits(&agents, &mut fut, 1).await;

            // Child delivers its final while `fut` is NOT being polled: `tx.send`
            // succeeds and `deliver_result` marks the exchange directly `consumed`
            // (with `history_seq IS NULL`) and skips `enqueue_peer`.
            let turn = TurnId::new();
            agents
                .ask(crate::communication::PeerTurnFinished {
                    session: child,
                    turn,
                    scope: None,
                    text: "final delivered before cancel".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let (pre_rec, _) = store
                .latest_child_result(child, parent, false)
                .await
                .unwrap()
                .expect("child result exchange recorded");
            let msg_id = pre_rec.receipt.id;
            assert_eq!(pre_rec.receipt.state, PeerMessageState::Consumed);
            assert!(
                store
                    .pending_exchanges(parent, 10)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(store.consumed_exchanges(parent).await.unwrap().is_empty());

            // Cancel fires BEFORE `fut` is polled again: biased select takes Cancel.
            cancel.cancel();
            let out = fut.await.unwrap();
            assert!(!out.is_error, "{}", out.content);
            let s = out.structured.expect("structured cancel output");
            assert_eq!(s["state"], "not_running");
            assert_eq!(s["reason"], "wait cancelled");
            assert_eq!(s["timeout_secs"], 30);
            assert_eq!(s["clamped"], false);
            assert_eq!(agents.ask(BlockingWaitCount).await.unwrap(), 0);

            // The unread exchange must have been released (pending or delivered as <message>).
            assert_exchange_released(&store, parent, msg_id, "final delivered before cancel").await;
        })
        .await
        .expect(
            "blocking_wait_peer_cancel_after_delivery_releases_message_and_clears_wait timed out",
        );
    }

    /// Timeout race test: a child final that lands at the exact deadline (so
    /// the `TimedOut` arm runs while the value sits unread in `rx`) must be
    /// returned by `rx.close(); try_recv()` rather than lost to `Timeout`.
    #[tokio::test]
    async fn blocking_wait_peer_timeout_race_returns_arrived_value() {
        tokio::time::timeout(Duration::from_secs(30), async {
            let (scratch, agents, store, _rt, parent, child, _actor) = blocking_rig(true).await;
            let cx = blocking_cx(scratch.path(), parent, "c-timeout-race");
            let agents_wait = agents.clone();
            let mut fut: std::pin::Pin<
                Box<dyn std::future::Future<Output = anyhow::Result<tools::ToolOutput>> + Send>,
            > = Box::pin(async move {
                crate::peers::call_wait_peer(
                    &agents_wait,
                    crate::peers::WaitPeerArgs {
                        to: "w1".into(),
                        until: vec!["final".into()],
                        timeout_secs: Some(5),
                    },
                    cx,
                )
                .await
            });

            poll_until_blocking_waits(&agents, &mut fut, 1).await;

            // Advance the clock past the 5 s deadline while `fut` is suspended,
            // then deliver the child's final so BOTH `sleep` and `rx` are ready on
            // the next poll (the biased `TimedOut` arm runs with the value in `rx`).
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(6)).await;
            tokio::time::resume();

            let turn = TurnId::new();
            agents
                .ask(crate::communication::PeerTurnFinished {
                    session: child,
                    turn,
                    scope: None,
                    text: "arrived right at deadline".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let out = fut.await.unwrap();
            assert!(!out.is_error, "{}", out.content);
            let s = out.structured.expect("structured result");
            assert_eq!(
                s["state"], "final",
                "send at deadline must return Final, not Timeout: {s}"
            );
            assert_eq!(s["text"], "arrived right at deadline");
            assert_eq!(s["timeout_secs"], 5);
            assert_eq!(s["clamped"], false);
            assert_eq!(agents.ask(BlockingWaitCount).await.unwrap(), 0);

            let msg_id: Uuid = s["id"].as_str().unwrap().parse().unwrap();
            assert_eq!(
                store.exchange_receipt(msg_id).await.unwrap().unwrap().state,
                PeerMessageState::Consumed
            );
        })
        .await
        .expect("blocking_wait_peer_timeout_race_returns_arrived_value timed out");
    }

    /// Cleanup & Drop tests (M10 + Drop unread release + Drop outside runtime):
    /// 1. Cancel before delivery clears `blocking_waits` and a later final
    ///    reaches the parent normally.
    /// 2. Timeout with no delivery clears `blocking_waits`.
    /// 3. Dropping a pending `wait_peer` future clears `blocking_waits`.
    /// 4. Dropping a `wait_peer` future after delivery (unread in `rx`) clears
    ///    `blocking_waits` and releases the exchange to the parent.
    /// 5. Dropping `BlockingWaitGuard` outside a Tokio runtime does not panic.
    #[tokio::test]
    async fn blocking_wait_peer_drop_and_timeout_clear_blocking_waits_and_release_unread() {
        tokio::time::timeout(Duration::from_secs(30), async {
            // Single supervisor + store with three running children (`w1`, `w2`, `w3`)
            // so all sub-scenarios stay isolated without opening three SQLite stores.
            let scratch = crate::test_dir("wait-peer-drop-clean");
            let mut a = agents_on(scratch.path().to_path_buf(), Some("a"), true).await;
            let parent = SessionId::new();
            a.store
                .create_session(parent, "m", None, None, None)
                .await
                .unwrap();
            let mut children = Vec::new();
            for name in ["w1", "w2", "w3"] {
                let child = SessionId::new();
                a.store
                    .create_session(child, "m", Some(parent), Some(name), None)
                    .await
                    .unwrap();
                let actor = AcpChild::spawn(AcpChild::new(
                    child,
                    "omp".into(),
                    acp::Transport::Dial(Arc::new(Offline)),
                    a.rt.data_dir.clone(),
                    None,
                    None,
                    None,
                    None,
                    None,
                    Duration::from_secs(60),
                    a.store.clone(),
                    a.rt.clone(),
                    Default::default(),
                    Vec::new(),
                ));
                a.sessions.insert(
                    child,
                    Live {
                        actor: LiveActor::Acp(actor),
                        parent: Some((parent, name.into())),
                        kind: crate::SessionKind::Chat,
                        direct_owner_turn: None,
                    },
                );
                a.running.insert(child);
                a.mirror(child).await;
                children.push(child);
            }
            let (child1, _child2, child3) = (children[0], children[1], children[2]);
            let store = a.store.clone();
            let rt = a.rt.clone();
            let agents = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());
            rt.subscribe::<Agents, AgentEvent>(&agents).await;

            // 1. Cancel before delivery -> blocking_waits empty; later final reaches parent.
            let cx = blocking_cx(scratch.path(), parent, "c-cancel-before");
            let cancel = cx.cancel.clone();
            let agents_wait = agents.clone();
            let mut fut: std::pin::Pin<
                Box<dyn std::future::Future<Output = anyhow::Result<tools::ToolOutput>> + Send>,
            > = Box::pin(async move {
                crate::peers::call_wait_peer(
                    &agents_wait,
                    crate::peers::WaitPeerArgs {
                        to: "w1".into(),
                        until: vec!["final".into()],
                        timeout_secs: Some(30),
                    },
                    cx,
                )
                .await
            });
            poll_until_blocking_waits(&agents, &mut fut, 1).await;
            cancel.cancel();
            let out = fut.await.unwrap();
            assert_eq!(out.structured.unwrap()["state"], "not_running");
            assert_eq!(agents.ask(BlockingWaitCount).await.unwrap(), 0);

            // Final arriving AFTER cancel is not swallowed.
            let turn = TurnId::new();
            agents
                .ask(crate::communication::PeerTurnFinished {
                    session: child1,
                    turn,
                    scope: None,
                    text: "arrived after cancel".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child1,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let (post_rec, _) = store
                .latest_child_result(child1, parent, false)
                .await
                .unwrap()
                .expect("post-cancel child result recorded");
            assert_exchange_released(&store, parent, post_rec.receipt.id, "arrived after cancel")
                .await;

            // 2. Timeout with no delivery -> blocking_waits empty (kills M10 timeout arm).
            let cx2 = blocking_cx(scratch.path(), parent, "c-timeout-clean");
            let agents_wait2 = agents.clone();
            let mut fut2: std::pin::Pin<
                Box<dyn std::future::Future<Output = anyhow::Result<tools::ToolOutput>> + Send>,
            > = Box::pin(async move {
                crate::peers::call_wait_peer(
                    &agents_wait2,
                    crate::peers::WaitPeerArgs {
                        to: "w2".into(),
                        until: vec!["final".into()],
                        timeout_secs: Some(5),
                    },
                    cx2,
                )
                .await
            });
            poll_until_blocking_waits(&agents, &mut fut2, 1).await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(6)).await;
            tokio::time::resume();
            let out2 = fut2.await.unwrap();
            assert_eq!(out2.structured.unwrap()["state"], "timeout");
            assert_eq!(
                agents.ask(BlockingWaitCount).await.unwrap(),
                0,
                "blocking_waits must be empty after timeout"
            );

            // 3. Drop while pending -> BlockingWaitGuard::drop clears blocking_waits (kills M10 Drop).
            let cx3 = blocking_cx(scratch.path(), parent, "c-drop-pending");
            let agents_wait3 = agents.clone();
            let mut fut3: std::pin::Pin<
                Box<dyn std::future::Future<Output = anyhow::Result<tools::ToolOutput>> + Send>,
            > = Box::pin(async move {
                crate::peers::call_wait_peer(
                    &agents_wait3,
                    crate::peers::WaitPeerArgs {
                        to: "w2".into(),
                        until: vec!["final".into()],
                        timeout_secs: Some(30),
                    },
                    cx3,
                )
                .await
            });
            poll_until_blocking_waits(&agents, &mut fut3, 1).await;
            drop(fut3);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while agents.ask(BlockingWaitCount).await.unwrap() != 0 {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "DropPeerMessageWait from BlockingWaitGuard::drop must clear blocking_waits"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }

            // 4. Drop after delivery (unread in rx) -> Drop releases the exchange.
            let cx4 = blocking_cx(scratch.path(), parent, "c-drop-after-delivery");
            let agents_wait4 = agents.clone();
            let mut fut4: std::pin::Pin<
                Box<dyn std::future::Future<Output = anyhow::Result<tools::ToolOutput>> + Send>,
            > = Box::pin(async move {
                crate::peers::call_wait_peer(
                    &agents_wait4,
                    crate::peers::WaitPeerArgs {
                        to: "w3".into(),
                        until: vec!["final".into()],
                        timeout_secs: Some(30),
                    },
                    cx4,
                )
                .await
            });
            poll_until_blocking_waits(&agents, &mut fut4, 1).await;
            let turn4 = TurnId::new();
            agents
                .ask(crate::communication::PeerTurnFinished {
                    session: child3,
                    turn: turn4,
                    scope: None,
                    text: "final before future drop".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child3,
                    turn: turn4,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let (rec4, _) = store
                .latest_child_result(child3, parent, false)
                .await
                .unwrap()
                .expect("child3 result recorded");
            drop(fut4);
            assert_exchange_released(&store, parent, rec4.receipt.id, "final before future drop")
                .await;
            assert_eq!(agents.ask(BlockingWaitCount).await.unwrap(), 0);

            // 5. Dropping BlockingWaitGuard outside a Tokio runtime does not panic.
            crate::peers::test_drop_guard_outside_runtime(agents, parent);
        })
        .await
        .expect(
            "blocking_wait_peer_drop_and_timeout_clear_blocking_waits_and_release_unread timed out",
        );
    }

    /// Coverage gap (M11): when `hand_off` sees `stopped_by_parent` with
    /// `stop_reason == "cancelled"`, `fail_final_waits` settles live `final`
    /// waiters with `not_running` ("child was stopped by parent").
    #[tokio::test]
    async fn blocking_wait_peer_fails_not_running_when_child_stopped_by_parent() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut rig = Rig::new().await;
            let (child, _actor) = rig.child("w1").await;
            rig.a.running.insert(child);
            rig.a.mirror(child).await;

            let outcome = rig
                .a
                .register_peer_message_wait(WaitPeerMessage {
                    session: rig.parent,
                    enclosing_call_id: "c-stop-parent".into(),
                    to: "w1".into(),
                    conditions: vec![PeerMessageCondition::Final],
                })
                .await
                .unwrap();
            let mut rx = match outcome {
                PeerMessageWaitOutcome::Pending { rx, .. } => rx,
                PeerMessageWaitOutcome::Ready(r) => panic!("expected Pending, got {r:?}"),
            };
            assert_eq!(rig.a.activity.blocking_waits.len(), 1);

            // Simulate child turn ending cancelled after being marked stopped_by_parent.
            rig.a.stopped_by_parent.insert(child);
            let turn = TurnId::new();
            rig.a.turn_finished(child, turn, "cancelled").await;

            let res = rx
                .try_recv()
                .expect("fail_final_waits must settle waiter on stop-by-parent");
            match res {
                PeerMessageWaitResult::NotRunning {
                    child: c,
                    name,
                    child_state,
                    reason,
                    ..
                } => {
                    assert_eq!(c, child);
                    assert_eq!(name, "w1");
                    assert_eq!(child_state, PeerStateWord::NotRunning);
                    assert_eq!(reason, "child was stopped by parent");
                }
                other => panic!("expected NotRunning, got {other:?}"),
            }
            assert!(rig.a.activity.blocking_waits.is_empty());
        })
        .await
        .expect("blocking_wait_peer_fails_not_running_when_child_stopped_by_parent timed out");
    }

    /// Coverage gap (M12): owner_answer on the sender's session settles a live
    /// blocking `wait_peer(to, until=["replied:<id>"])`.
    #[tokio::test]
    async fn blocking_wait_peer_settles_on_owner_answer() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let (scratch, agents, store, _rt, parent, child, _actor) = blocking_rig(true).await;
            let from_parent = format!("session:{parent}");
            let to_child = format!("session:{child}");
            let orig = store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &from_parent,
                    recipient: &to_child,
                    sender_session: Some(parent),
                    recipient_session: Some(child),
                    request_id: Some("req-owner-answer"),
                    reply_to: None,
                    request_scope: None,
                    generation: 1,
                    body: "need answer",
                })
                .await
                .unwrap();

            let cx = blocking_cx(scratch.path(), parent, "c-owner-answer");
            let agents_wait = agents.clone();
            let req_id = orig.id;
            let mut handle = tokio::spawn(async move {
                crate::peers::call_wait_peer(
                    &agents_wait,
                    crate::peers::WaitPeerArgs {
                        to: "w1".into(),
                        until: vec![format!("replied:{req_id}")],
                        timeout_secs: Some(10),
                    },
                    cx,
                )
                .await
                .unwrap()
            });

            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while agents.ask(BlockingWaitCount).await.unwrap() < 1 {
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(!handle.is_finished());

            agents
                .ask(crate::communication::AnswerPeerRequest {
                    session: parent,
                    reply_to: orig.id,
                    text: "owner resolved it".into(),
                })
                .await
                .unwrap();

            let out = tokio::time::timeout(Duration::from_secs(2), &mut handle)
                .await
                .expect("owner_answer must settle wait_peer promptly")
                .unwrap();
            assert!(!out.is_error, "{}", out.content);
            let s = out.structured.expect("structured reply");
            assert_eq!(s["state"], "replied");
            assert_eq!(s["reply_to"], orig.id.to_string());
            assert_eq!(s["text"], "owner resolved it");
            assert_eq!(s["child"], child.to_string());
            assert_eq!(s["timeout_secs"], 10);
            assert_eq!(s["clamped"], false);
            assert_eq!(agents.ask(BlockingWaitCount).await.unwrap(), 0);
        })
        .await
        .expect("blocking_wait_peer_settles_on_owner_answer timed out");
    }

    /// A cancelled parallel tool batch whose `wait_peer` already finished and
    /// journaled a terminal `tool_calls` row keeps that real output (final text
    /// included) in the saved batch message, so `Turn::finish_batch` must leave
    /// the exchange `consumed` and NOT also release a duplicate `<message>`.
    #[test]
    fn blocking_wait_peer_cancelled_batch_does_not_duplicate_terminal_final() {
        crate::with_test_registry(async {
            tokio::time::timeout(Duration::from_secs(20), async {
            use std::sync::atomic::{AtomicUsize, Ordering};
            use wiremock::matchers::{method, path};
            use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

            #[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
            struct HoldArgs {}

            struct HoldUntilCancelTool {
                entered: Arc<tokio::sync::Notify>,
            }

            #[async_trait::async_trait]
            impl tools::Tool for HoldUntilCancelTool {
                const NAME: &'static str = "test_hold_cancel";
                const RISK: tools::Risk = tools::Risk::ReadOnly;
                const RETURNS: &'static str = "str";
                type Args = HoldArgs;

                fn promotable(&self) -> bool {
                    false
                }

                fn description(&self) -> String {
                    "Test helper that blocks until cancelled.".into()
                }

                async fn call(
                    &self,
                    _args: HoldArgs,
                    cx: tools::ToolCx,
                ) -> anyhow::Result<tools::ToolOutput> {
                    self.entered.notify_one();
                    cx.cancel.cancelled().await;
                    Ok(tools::ToolOutput::err("cancelled"))
                }
            }

            struct BatchCancelProvider {
                parent_key: String,
                calls: Arc<AtomicUsize>,
                saw_followup: Arc<tokio::sync::Notify>,
                released_hit: Arc<std::sync::atomic::AtomicBool>,
                tool_seen: Arc<std::sync::atomic::AtomicBool>,
            }

            impl Respond for BatchCancelProvider {
                fn respond(&self, req: &Request) -> ResponseTemplate {
                    let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                    let is_main_turn = body["prompt_cache_key"].as_str()
                        == Some(self.parent_key.as_str())
                        && body["tools"].as_array().is_some_and(|t| !t.is_empty());
                    let chunk = |choices: serde_json::Value| json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": choices});
                    if !is_main_turn {
                        let sse = format!(
                            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            chunk(json!([{"index": 0, "delta": {"role": "assistant", "content": "ok"}, "finish_reason": null}])),
                            chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                            json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                            "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}}),
                        );
                        return ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream");
                    }
                    let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        let wait_args = json!({
                            "to": "kid",
                            "until": ["final"],
                            "timeout_secs": 30
                        });
                        let sse = format!(
                            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            chunk(json!([{
                                "index": 0,
                                "delta": {
                                    "role": "assistant",
                                    "tool_calls": [
                                        {
                                            "index": 0,
                                            "id": "call_wait_batch",
                                            "type": "function",
                                            "function": {"name": "wait_peer", "arguments": wait_args.to_string()}
                                        },
                                        {
                                            "index": 1,
                                            "id": "call_hold_batch",
                                            "type": "function",
                                            "function": {"name": "test_hold_cancel", "arguments": "{}"}
                                        }
                                    ]
                                },
                                "finish_reason": null
                            }])),
                            chunk(json!([{"index": 0, "delta": {}, "finish_reason": "tool_calls"}])),
                            json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}}),
                        );
                        ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                    } else {
                        if body["messages"].as_array().is_some_and(|msgs| {
                            msgs.iter().any(|m| {
                                m["role"] == "user"
                                    && m["content"].as_str().is_some_and(|c| {
                                        c.contains("<message ") && c.contains("batch-cancel final 77")
                                    })
                            })
                        }) {
                            self.released_hit.store(true, Ordering::SeqCst);
                        }
                        if body["messages"].as_array().is_some_and(|msgs| {
                            msgs.iter().any(|m| {
                                m["role"] == "tool"
                                    && m.to_string().contains("batch-cancel final 77")
                            })
                        }) {
                            self.tool_seen.store(true, Ordering::SeqCst);
                        }
                        self.saw_followup.notify_one();
                        let sse = format!(
                            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            chunk(json!([{"index": 0, "delta": {"role": "assistant", "content": "Got follow-up."}, "finish_reason": null}])),
                            chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                            json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                            "usage": {"prompt_tokens": 20, "completion_tokens": 3, "total_tokens": 23}}),
                        );
                        ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                    }
                }
            }

            crate::loop_::advisor_tests::clear_stale::<Agents>(AGENT_ACTOR);
            let reg_scratch = crate::test_dir("wait-peer-batch-cancel-reg");
            let reg_rt =
                runtime::Runtime::new(figment::Figment::new(), reg_scratch.path().to_path_buf());
            tools::registry::start(&reg_rt).await.unwrap();
            let reg = ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
                .unwrap()
                .unwrap();
            let hold_entered = Arc::new(tokio::sync::Notify::new());
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(crate::peers::WaitPeerTool)))
                .await;
            let _ = reg
                .ask(tools::RegisterTool(Arc::new(HoldUntilCancelTool {
                    entered: hold_entered.clone(),
                })))
                .await;

            let parent = SessionId::new();
            let calls = Arc::new(AtomicUsize::new(0));
            let saw_followup = Arc::new(tokio::sync::Notify::new());
            let released_hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let tool_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/chat/completions"))
                .respond_with(BatchCancelProvider {
                    parent_key: parent.to_string(),
                    calls: calls.clone(),
                    saw_followup: saw_followup.clone(),
                    released_hit: released_hit.clone(),
                    tool_seen: tool_seen.clone(),
                })
                .mount(&server)
                .await;

            let scratch = crate::test_dir("wait-peer-batch-cancel");
            let mut a = agents_on(scratch.path().to_path_buf(), None, true).await;
            a.set_test_keyed(|p| p == "fake");
            a.test_auth()
                .gateways
                .write()
                .unwrap_or_else(|p| p.into_inner())
                .insert(
                    "fake".into(),
                    crate::providers::Gateway {
                        base_url: format!("{}/v1/", server.uri()),
                        key: "k".into(),
                        runtime: None,
                        protocol: None,
                    },
                );
            a.store
                .create_session(parent, "fake/m", None, None, None)
                .await
                .unwrap();
            let child = SessionId::new();
            a.store
                .create_session(child, "fake/m", Some(parent), Some("kid"), None)
                .await
                .unwrap();
            let child_actor = AcpChild::spawn(AcpChild::new(
                child,
                "omp".into(),
                acp::Transport::Dial(Arc::new(Offline)),
                a.rt.data_dir.clone(),
                None,
                None,
                None,
                None,
                None,
                Duration::from_secs(60),
                a.store.clone(),
                a.rt.clone(),
                Default::default(),
                Vec::new(),
            ));
            a.sessions.insert(
                child,
                Live {
                    actor: LiveActor::Acp(child_actor),
                    parent: Some((parent, "kid".into())),
                    kind: crate::SessionKind::Chat,
                    direct_owner_turn: None,
                },
            );
            a.running.insert(child);
            a.mirror(child).await;

            let store = a.store.clone();
            let rt = a.rt.clone();
            reg.ask(tools::InstallJournal(Arc::new(
                crate::durability::journal::StoreJournal(Arc::new(store.clone())),
            )))
            .await
            .unwrap();
            let agents = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());
            agents.register(AGENT_ACTOR).unwrap();
            rt.subscribe::<Agents, AgentEvent>(&agents).await;

            agents
                .ask(crate::SendInput {
                    session: Some(parent),
                    text: "Run parallel batch".into(),
                    files: Vec::new(),
                    delivery: crate::Delivery::default(),
                    id: None,
                    channel: None,
                    origin: Some(crate::InputOrigin::User),
                })
                .await
                .unwrap();

            // Wait until both tools in the batch are live (hold tool entered + wait_peer registered).
            tokio::time::timeout(Duration::from_secs(5), hold_entered.notified())
                .await
                .expect("hold tool should start");
            let reg_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while agents.ask(BlockingWaitCount).await.unwrap() < 1 {
                assert!(tokio::time::Instant::now() < reg_deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }

            // Child delivers its final -> `wait_peer` finishes & journals `call_finished`,
            // while `test_hold_cancel` keeps the batch open.
            let child_turn = TurnId::new();
            agents
                .ask(crate::communication::PeerTurnFinished {
                    session: child,
                    turn: child_turn,
                    scope: None,
                    text: "batch-cancel final 77".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn: child_turn,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            // Wait until `wait_peer` has finished and committed its journal row.
            let wait_done_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let msg_id = loop {
                if let Ok(Some((rec, _))) = store.latest_child_result(child, parent, false).await
                    && rec.receipt.state == PeerMessageState::Consumed
                    && agents.ask(BlockingWaitCount).await.unwrap() == 0
                {
                    let row_state: Option<String> = sqlx::query_scalar(
                        "SELECT state FROM tool_calls WHERE session_id = ? AND call_id = ?",
                    )
                    .bind(parent.to_string())
                    .bind("call_wait_batch")
                    .fetch_optional(store.pool())
                    .await
                    .unwrap_or(None);
                    if row_state.as_deref() == Some("finished") {
                        break rec.receipt.id;
                    }
                }
                assert!(tokio::time::Instant::now() < wait_done_deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            };

            // Now cancel the parent's turn while the sibling tool is still running.
            agents
                .ask(crate::Cancel {
                    session: parent,
                    keep: None,
                    scope: crate::CancelScope::default(),
                    reason: crate::CancelReason::default(),
                    hold_queue: false,
                })
                .await
                .unwrap();

            // `finish_batch` saved the real `wait_peer` output from its
            // terminal `tool_calls` row into the batch message; it must leave
            // `msg_id` consumed rather than releasing a duplicate `<message>`.
            let batch_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let msgs = store.messages(parent).await.unwrap();
                let has_batch = msgs.iter().any(|(_, m)| {
                    let s = format!("{m:?}");
                    s.contains("batch-cancel final 77") && s.contains("cancelled by user")
                });
                if has_batch {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < batch_deadline,
                    "cancelled batch message with terminal wait_peer output was not persisted"
                );
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            // Allow any unintended `ReleaseWaitedMessage` wake to hit the
            // provider; if none arrives (expected), trigger a normal follow-up
            // turn so the provider inspects the next prompt's full history.
            let _ = tokio::time::timeout(Duration::from_millis(250), saw_followup.notified()).await;
            if calls.load(Ordering::SeqCst) < 2 {
                agents
                    .ask(crate::SendInput {
                        session: Some(parent),
                        text: "continue".into(),
                        files: Vec::new(),
                        delivery: crate::Delivery::default(),
                        id: None,
                        channel: None,
                        origin: Some(crate::InputOrigin::User),
                    })
                    .await
                    .unwrap();
                let followup_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                while calls.load(Ordering::SeqCst) < 2 {
                    assert!(
                        tokio::time::Instant::now() < followup_deadline,
                        "follow-up turn did not reach provider"
                    );
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            }
            assert!(
                !(released_hit.load(Ordering::SeqCst) && tool_seen.load(Ordering::SeqCst)),
                "PROBE DUP: the follow-up turn carries the wait_peer tool result with the final text AND the released <message>"
            );
            assert!(
                tool_seen.load(Ordering::SeqCst),
                "follow-up turn must carry the saved wait_peer tool result with the final text"
            );
            assert!(
                !released_hit.load(Ordering::SeqCst),
                "cancelled batch already persisted the wait_peer tool result and must not also deliver a duplicate <message>"
            );
            assert_eq!(
                store.exchange_receipt(msg_id).await.unwrap().unwrap().state,
                PeerMessageState::Consumed,
                "exchange must stay consumed when its terminal wait_peer output was kept in the batch"
            );
            assert!(
                store.pending_exchanges(parent, 10).await.unwrap().is_empty(),
                "exchange must not be re-queued as pending"
            );
            assert!(
                store.consumed_exchanges(parent).await.unwrap().is_empty(),
                "exchange must not be linked into history as a second <message> row"
            );

            agents.kill();
            agents.wait_for_shutdown().await;
            })
            .await
            .expect("blocking_wait_peer_cancelled_batch_does_not_duplicate_terminal_final timed out");
        });
    }

    /// Non-blocking coverage: native child (`LiveActor::Native`) works with
    /// blocking `wait_peer(until=["final"])`, and reports `timeout_secs` +
    /// `clamped` on `Final`.
    #[tokio::test]
    async fn blocking_wait_peer_works_with_native_child() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let scratch = crate::test_dir("wait-peer-native-child");
            let mut a = agents_on(scratch.path().to_path_buf(), Some("a"), true).await;
            let parent = SessionId::new();
            a.store
                .create_session(parent, "m", None, None, None)
                .await
                .unwrap();
            let child = SessionId::new();
            a.store
                .create_session(child, "m", Some(parent), Some("native-kid"), None)
                .await
                .unwrap();
            let actor = a.actor(child).await.unwrap();
            assert!(matches!(actor, LiveActor::Native(_)));
            a.running.insert(child);
            a.mirror(child).await;
            let store = a.store.clone();
            let rt = a.rt.clone();
            let agents = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());
            rt.subscribe::<Agents, AgentEvent>(&agents).await;

            let agents_wait = agents.clone();
            let dir = scratch.path().to_path_buf();
            let mut handle = tokio::spawn(async move {
                crate::peers::call_wait_peer(
                    &agents_wait,
                    crate::peers::WaitPeerArgs {
                        to: "native-kid".into(),
                        until: vec!["final".into()],
                        timeout_secs: Some(9999),
                    },
                    blocking_cx(&dir, parent, "c-native-final"),
                )
                .await
                .unwrap()
            });

            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while agents.ask(BlockingWaitCount).await.unwrap() < 1 {
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(!handle.is_finished());

            let turn = TurnId::new();
            agents
                .ask(crate::communication::PeerTurnFinished {
                    session: child,
                    turn,
                    scope: None,
                    text: "native final 123".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            let out = tokio::time::timeout(Duration::from_secs(2), &mut handle)
                .await
                .expect("native child final should wake wait_peer")
                .unwrap();
            assert!(!out.is_error, "{}", out.content);
            let s = out.structured.expect("structured final");
            assert_eq!(s["state"], "final");
            assert_eq!(s["text"], "native final 123");
            assert_eq!(s["timeout_secs"], 3600);
            assert_eq!(s["clamped"], true);
            let msg_id: Uuid = s["id"].as_str().unwrap().parse().unwrap();
            assert_eq!(
                store.exchange_receipt(msg_id).await.unwrap().unwrap().state,
                PeerMessageState::Consumed
            );
        })
        .await
        .expect("blocking_wait_peer_works_with_native_child timed out");
    }

    /// Non-blocking coverage: state-watch `wait_peer` reports `timeout_secs` +
    /// `clamped` when clamped at 3600 s, and blocking `wait_peer` refuses when
    /// communication is off (no `generation: None` waiter).
    #[tokio::test]
    async fn blocking_wait_peer_state_watch_clamp_and_comm_off_refusal() {
        tokio::time::timeout(Duration::from_secs(15), async {
            // 1. State-watch clamping reported honestly in structured output and text.
            let (scratch, agents, _store, _rt, parent, _child, _actor) = blocking_rig(true).await;
            let out = crate::peers::call_wait_peer(
                &agents,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec!["done".into()],
                    timeout_secs: Some(9999),
                },
                blocking_cx(scratch.path(), parent, "c-state-clamp"),
            )
            .await
            .unwrap();
            assert!(!out.is_error, "{}", out.content);
            assert!(
                out.content.contains("clamped to 3600s"),
                "state-watch text should report clamp: {}",
                out.content
            );
            let s = out.structured.expect("structured state-watch");
            assert_eq!(s["timeout_secs"], 3600);
            assert_eq!(s["clamped"], true);

            // 2. Communication off -> blocking wait_peer refuses instead of registering generation: None.
            let scratch_off = crate::test_dir("wait-peer-comm-off");
            let mut a = agents_on(scratch_off.path().to_path_buf(), Some("a"), false).await;
            let parent_off = SessionId::new();
            a.store
                .create_session(parent_off, "m", None, None, None)
                .await
                .unwrap();
            let child_off = SessionId::new();
            a.store
                .create_session(child_off, "m", Some(parent_off), Some("w1"), None)
                .await
                .unwrap();
            let actor_off = AcpChild::spawn(AcpChild::new(
                child_off,
                "omp".into(),
                acp::Transport::Dial(Arc::new(Offline)),
                a.rt.data_dir.clone(),
                None,
                None,
                None,
                None,
                None,
                Duration::from_secs(60),
                a.store.clone(),
                a.rt.clone(),
                Default::default(),
                Vec::new(),
            ));
            a.sessions.insert(
                child_off,
                Live {
                    actor: LiveActor::Acp(actor_off),
                    parent: Some((parent_off, "w1".into())),
                    kind: crate::SessionKind::Chat,
                    direct_owner_turn: None,
                },
            );
            a.running.insert(child_off);
            let agents_off = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());

            let out_off = crate::peers::call_wait_peer(
                &agents_off,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec!["final".into()],
                    timeout_secs: Some(5),
                },
                blocking_cx(scratch_off.path(), parent_off, "c-comm-off"),
            )
            .await
            .unwrap();
            assert!(
                out_off.is_error,
                "blocking wait_peer must refuse when communication is off: {}",
                out_off.content
            );
            assert_eq!(agents_off.ask(BlockingWaitCount).await.unwrap(), 0);
        })
        .await
        .expect("blocking_wait_peer_state_watch_clamp_and_comm_off_refusal timed out");
    }

    /// A cancelled re-read of an already-consumed final (idle child) must not
    /// flip the exchange back to `accepted` or re-queue it as a new `<message>`.
    #[tokio::test]
    async fn blocking_wait_peer_reread_cancel_does_not_redeliver_seen_final() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let (scratch, agents, store, _rt, parent, child, _actor) = blocking_rig(true).await;
            let agents_wait = agents.clone();
            let dir = scratch.path().to_path_buf();
            let handle = tokio::spawn(async move {
                crate::peers::call_wait_peer(
                    &agents_wait,
                    crate::peers::WaitPeerArgs {
                        to: "w1".into(),
                        until: vec!["final".into()],
                        timeout_secs: Some(5),
                    },
                    blocking_cx(&dir, parent, "c-first"),
                )
                .await
                .unwrap()
            });
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while agents.ask(BlockingWaitCount).await.unwrap() < 1 {
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let turn = TurnId::new();
            agents
                .ask(crate::communication::PeerTurnFinished {
                    session: child,
                    turn,
                    scope: None,
                    text: "seen final 5".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let out = tokio::time::timeout(Duration::from_secs(2), handle)
                .await
                .unwrap()
                .unwrap();
            let s = out.structured.expect("structured");
            assert_eq!(s["state"], "final");
            let msg_id: Uuid = s["id"].as_str().unwrap().parse().unwrap();
            assert_eq!(
                store.exchange_receipt(msg_id).await.unwrap().unwrap().state,
                PeerMessageState::Consumed
            );
            // The model has now seen "seen final 5". A second wait on the idle child, cancelled:
            let cx = blocking_cx(scratch.path(), parent, "c-second");
            cx.cancel.cancel();
            let out2 = crate::peers::call_wait_peer(
                &agents,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec!["final".into()],
                    timeout_secs: Some(5),
                },
                cx,
            )
            .await
            .unwrap();
            assert!(!out2.is_error, "{}", out2.content);
            let _ = agents.ask(BlockingWaitCount).await.unwrap();
            let st = store.exchange_receipt(msg_id).await.unwrap().unwrap().state;
            let pending = store.pending_exchanges(parent, 10).await.unwrap().len();
            let linked = store.consumed_exchanges(parent).await.unwrap().len();
            assert_eq!(
                (st, pending, linked),
                (PeerMessageState::Consumed, 0, 0),
                "an already-seen final was flipped back to accepted / re-delivered as <message>"
            );
        })
        .await
        .expect("blocking_wait_peer_reread_cancel_does_not_redeliver_seen_final timed out");
    }

    /// Cancelling a `wait_peer` that re-read or co-observed an exchange consumed
    /// by another caller (`await_reply`, `parent_answered`, an earlier reply
    /// read, or a spared direct-consumed child result) must never flip that
    /// exchange back to `accepted` or enqueue it.
    #[tokio::test]
    async fn blocking_wait_peer_cancel_does_not_flip_foreign_consumed_exchanges() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let (scratch, agents, store, _rt, parent, child, _actor) = blocking_rig(true).await;
            let parent_key = format!("session:{parent}");
            let child_key = format!("session:{child}");

            // 1. Reply already consumed directly (e.g. by `await_reply`):
            //    cancelled `wait_peer(replied:<req>)` re-reads it via Step 1
            //    `latest_reply_from` and must NOT flip it back to `accepted`.
            let orig = store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &parent_key,
                    recipient: &child_key,
                    sender_session: Some(parent),
                    recipient_session: Some(child),
                    request_id: None,
                    reply_to: None,
                    request_scope: None,
                    generation: 0,
                    body: "ask question",
                })
                .await
                .unwrap();
            let reply = store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &child_key,
                    recipient: &parent_key,
                    sender_session: Some(child),
                    recipient_session: Some(parent),
                    request_id: None,
                    reply_to: Some(orig.id),
                    request_scope: None,
                    generation: 0,
                    body: "direct reply",
                })
                .await
                .unwrap();
            store
                .consume_exchange_direct(reply.id, parent, 0)
                .await
                .unwrap()
                .expect("reply direct-consumed");
            let cx_reply = blocking_cx(scratch.path(), parent, "c-foreign-reply");
            cx_reply.cancel.cancel();
            let _ = crate::peers::call_wait_peer(
                &agents,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec![format!("replied:{}", orig.id)],
                    timeout_secs: Some(5),
                },
                cx_reply,
            )
            .await
            .unwrap();
            let _ = agents.ask(BlockingWaitCount).await.unwrap();
            assert_eq!(
                store.exchange_receipt(reply.id).await.unwrap().unwrap().state,
                PeerMessageState::Consumed,
                "cancelled re-read of a direct-consumed reply must not flip it back to accepted"
            );
            assert!(
                store.pending_exchanges(parent, 10).await.unwrap().is_empty(),
                "no pending exchange should be queued after cancelled foreign reply re-read"
            );
            assert!(
                store.consumed_exchanges(parent).await.unwrap().is_empty(),
                "no history_seq <message> should be linked after cancelled foreign reply re-read"
            );

            // 2. Live `wait_peer(final)` co-observing a `parent_answered`
            //    direct-consumed child final (simulated via `settle_final_waits`
            //    with `take_ownership = false`): cancelling before poll must
            //    NOT flip the exchange back to `accepted`.
            let child_turn = TurnId::new();
            let final_ex = store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &child_key,
                    recipient: &parent_key,
                    sender_session: Some(child),
                    recipient_session: Some(parent),
                    request_id: Some(&format!("result:{child_turn}")),
                    reply_to: None,
                    request_scope: None,
                    generation: 0,
                    body: "parent answered final",
                })
                .await
                .unwrap();
            store
                .consume_exchange_direct(final_ex.id, parent, 0)
                .await
                .unwrap()
                .expect("final direct-consumed (spared / parent_answered)");
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn: child_turn,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let cx_final = blocking_cx(scratch.path(), parent, "c-foreign-final");
            cx_final.cancel.cancel();
            let _ = crate::peers::call_wait_peer(
                &agents,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec!["final".into()],
                    timeout_secs: Some(5),
                },
                cx_final,
            )
            .await
            .unwrap();
            let _ = agents.ask(BlockingWaitCount).await.unwrap();
            assert_eq!(
                store
                    .exchange_receipt(final_ex.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .state,
                PeerMessageState::Consumed,
                "cancelled re-read of a spared / parent_answered final must not flip it back to accepted"
            );
            assert!(
                store.pending_exchanges(parent, 10).await.unwrap().is_empty(),
                "no pending exchange should be queued after cancelled foreign final re-read"
            );
            assert!(
                store.consumed_exchanges(parent).await.unwrap().is_empty(),
                "no history_seq <message> should be linked after cancelled foreign final re-read"
            );
        })
        .await
        .expect("blocking_wait_peer_cancel_does_not_flip_foreign_consumed_exchanges timed out");
    }

    /// PROBE (reviewer): a re-read of an already-consumed final (idle child) must not be
    /// released as a new `<message>` when the second wait is cancelled.
    #[tokio::test]
    async fn probe_reread_cancel_does_not_redeliver_seen_final() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let (scratch, agents, store, _rt, parent, child, _actor) = blocking_rig(true).await;
            let agents_wait = agents.clone();
            let dir = scratch.path().to_path_buf();
            let handle = tokio::spawn(async move {
                crate::peers::call_wait_peer(
                    &agents_wait,
                    crate::peers::WaitPeerArgs {
                        to: "w1".into(),
                        until: vec!["final".into()],
                        timeout_secs: Some(5),
                    },
                    blocking_cx(&dir, parent, "c-first"),
                )
                .await
                .unwrap()
            });
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while agents.ask(BlockingWaitCount).await.unwrap() < 1 {
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let turn = TurnId::new();
            agents
                .ask(crate::communication::PeerTurnFinished {
                    session: child,
                    turn,
                    scope: None,
                    text: "seen final 5".into(),
                    stop_reason: "end_turn".into(),
                    tools: Vec::new(),
                })
                .await
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let out = tokio::time::timeout(Duration::from_secs(2), handle)
                .await
                .unwrap()
                .unwrap();
            let s = out.structured.expect("structured");
            assert_eq!(s["state"], "final");
            let msg_id: Uuid = s["id"].as_str().unwrap().parse().unwrap();
            assert_eq!(
                store.exchange_receipt(msg_id).await.unwrap().unwrap().state,
                PeerMessageState::Consumed
            );
            // The model has now seen "seen final 5". A second wait on the idle child, cancelled:
            let cx = blocking_cx(scratch.path(), parent, "c-second");
            cx.cancel.cancel();
            let _out2 = crate::peers::call_wait_peer(
                &agents,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec!["final".into()],
                    timeout_secs: Some(5),
                },
                cx,
            )
            .await
            .unwrap();
            let _ = agents.ask(BlockingWaitCount).await.unwrap();
            let st = store.exchange_receipt(msg_id).await.unwrap().unwrap().state;
            let pending = store.pending_exchanges(parent, 10).await.unwrap().len();
            assert_eq!(
                (st, pending),
                (PeerMessageState::Consumed, 0),
                "PROBE REREAD: an already-seen final was flipped back to accepted / re-queued"
            );
        })
        .await
        .expect("probe_reread_cancel_does_not_redeliver_seen_final timed out");
    }

    /// Helper: attach a live running ACP child named `name` under `parent`.
    async fn attach_running_child(a: &mut Agents, parent: SessionId, name: &str) -> SessionId {
        let child = SessionId::new();
        a.store
            .create_session(child, "fake/m", Some(parent), Some(name), None)
            .await
            .unwrap();
        let child_actor = AcpChild::spawn(AcpChild::new(
            child,
            "omp".into(),
            acp::Transport::Dial(Arc::new(Offline)),
            a.rt.data_dir.clone(),
            None,
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            a.store.clone(),
            a.rt.clone(),
            Default::default(),
            Vec::new(),
        ));
        a.sessions.insert(
            child,
            Live {
                actor: LiveActor::Acp(child_actor),
                parent: Some((parent, name.to_owned())),
                kind: crate::SessionKind::Chat,
                direct_owner_turn: None,
            },
        );
        a.running.insert(child);
        a.mirror(child).await;
        child
    }

    /// Helper: deliver a child's turn-final message and finish its turn.
    async fn finish_child_turn(agents: &ActorRef<Agents>, child: SessionId, text: &str) {
        let child_turn = TurnId::new();
        agents
            .ask(crate::communication::PeerTurnFinished {
                session: child,
                turn: child_turn,
                scope: None,
                text: text.to_owned(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .ask(AgentEvent::TurnFinished {
                session: child,
                turn: child_turn,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
    }

    /// BLOCKING 1 (sequential): a python-hosted cell runs `r1 = await wait_peer("w1")`
    /// then `r2 = await wait_peer("w2")`. `w1` returns and consumes its final; the
    /// user cancels while waiting on `w2`. `w1`'s final must arrive exactly once as
    /// a released `<message>` (not lost with the cancelled python cell).
    #[test]
    fn blocking_wait_peer_python_two_wait_cell_cancelled_releases_first_final_once() {
        crate::with_test_registry(async {
            tokio::time::timeout(Duration::from_secs(25), async {
                use std::sync::atomic::{AtomicUsize, Ordering};
                use wiremock::matchers::{method, path};
                use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

                let Some(pool) = crate::repl::test_pool(2).await else {
                    panic!(
                        "python worker required for blocking_wait_peer_python_two_wait_cell_cancelled_releases_first_final_once"
                    );
                };

                struct PyCancelProvider {
                    parent_key: String,
                    code: String,
                    call_id: String,
                    needle: String,
                    calls: Arc<AtomicUsize>,
                    saw_followup: Arc<tokio::sync::Notify>,
                    released_hits: Arc<AtomicUsize>,
                    tool_hits: Arc<AtomicUsize>,
                }

                impl Respond for PyCancelProvider {
                    fn respond(&self, req: &Request) -> ResponseTemplate {
                        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                        let is_main = body["prompt_cache_key"].as_str()
                            == Some(self.parent_key.as_str())
                            && body["tools"].as_array().is_some_and(|t| !t.is_empty());
                        let chunk = |choices: serde_json::Value| {
                            json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": choices})
                        };
                        if !is_main {
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{"index": 0, "delta": {"role": "assistant", "content": "ok"}, "finish_reason": null}])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}}),
                            );
                            return ResponseTemplate::new(200)
                                .set_body_raw(sse, "text/event-stream");
                        }
                        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if n == 1 {
                            let args = json!({ "code": self.code });
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{
                                    "index": 0,
                                    "delta": {
                                        "role": "assistant",
                                        "tool_calls": [{
                                            "index": 0,
                                            "id": self.call_id,
                                            "type": "function",
                                            "function": {"name": "python", "arguments": args.to_string()}
                                        }]
                                    },
                                    "finish_reason": null
                                }])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "tool_calls"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}}),
                            );
                            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                        } else {
                            if let Some(msgs) = body["messages"].as_array() {
                                let rel = msgs
                                    .iter()
                                    .filter(|m| {
                                        m["role"] == "user"
                                            && m["content"].as_str().is_some_and(|c| {
                                                c.contains("<message ") && c.contains(&self.needle)
                                            })
                                    })
                                    .count();
                                self.released_hits.store(rel, Ordering::SeqCst);
                                let tool = msgs
                                    .iter()
                                    .filter(|m| {
                                        m["role"] == "tool"
                                            && m.to_string().contains(&self.needle)
                                    })
                                    .count();
                                self.tool_hits.store(tool, Ordering::SeqCst);
                            }
                            self.saw_followup.notify_one();
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{"index": 0, "delta": {"role": "assistant", "content": "Got released final."}, "finish_reason": null}])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 20, "completion_tokens": 3, "total_tokens": 23}}),
                            );
                            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                        }
                    }
                }

                crate::loop_::advisor_tests::clear_stale::<Agents>(AGENT_ACTOR);
                let reg_scratch = crate::test_dir("wait-peer-py-seq-cancel-reg");
                let reg_rt = runtime::Runtime::new(
                    figment::Figment::new(),
                    reg_scratch.path().to_path_buf(),
                );
                tools::registry::start(&reg_rt).await.unwrap();
                let reg = ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
                    .unwrap()
                    .unwrap();
                let _ = reg
                    .ask(tools::RegisterTool(Arc::new(crate::peers::WaitPeerTool)))
                    .await;

                let parent = SessionId::new();
                let calls = Arc::new(AtomicUsize::new(0));
                let saw_followup = Arc::new(tokio::sync::Notify::new());
                let released_hits = Arc::new(AtomicUsize::new(0));
                let tool_hits = Arc::new(AtomicUsize::new(0));
                let server = MockServer::start().await;
                Mock::given(method("POST"))
                    .and(path("/v1/chat/completions"))
                    .respond_with(PyCancelProvider {
                        parent_key: parent.to_string(),
                        code: concat!(
                            "r1 = await wait_peer(to='w1', until=['final'], timeout_secs=30)\n",
                            "r2 = await wait_peer(to='w2', until=['final'], timeout_secs=30)\n",
                            "print(r1, r2)\n"
                        )
                        .into(),
                        call_id: "call_py_seq".into(),
                        needle: "py-seq-final-1".into(),
                        calls: calls.clone(),
                        saw_followup: saw_followup.clone(),
                        released_hits: released_hits.clone(),
                        tool_hits: tool_hits.clone(),
                    })
                    .mount(&server)
                    .await;

                let scratch = crate::test_dir("wait-peer-py-seq-cancel");
                let mut a = agents_on(scratch.path().to_path_buf(), None, true).await;
                a.pool = Some(pool);
                a.set_test_keyed(|p| p == "fake");
                a.test_auth()
                    .gateways
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(
                        "fake".into(),
                        crate::providers::Gateway {
                            base_url: format!("{}/v1/", server.uri()),
                            key: "k".into(),
                            runtime: None,
                            protocol: None,
                        },
                    );
                a.store
                    .create_session(parent, "fake/m", None, None, None)
                    .await
                    .unwrap();
                let w1 = attach_running_child(&mut a, parent, "w1").await;
                let _w2 = attach_running_child(&mut a, parent, "w2").await;

                let store = a.store.clone();
                let rt = a.rt.clone();
                reg.ask(tools::InstallJournal(Arc::new(
                    crate::durability::journal::StoreJournal(Arc::new(store.clone())),
                )))
                .await
                .unwrap();
                let agents = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());
                agents.register(AGENT_ACTOR).unwrap();
                rt.subscribe::<Agents, AgentEvent>(&agents).await;

                agents
                    .ask(crate::SendInput {
                        session: Some(parent),
                        text: "Wait for w1 then w2 in python".into(),
                        files: Vec::new(),
                        delivery: crate::Delivery::default(),
                        id: None,
                        channel: None,
                        origin: Some(crate::InputOrigin::User),
                    })
                    .await
                    .unwrap();

                // Wait until python cell enters wait_peer("w1").
                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while agents.ask(BlockingWaitCount).await.unwrap() < 1 {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "python cell did not start wait_peer(w1)"
                    );
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }

                // w1 finishes -> consumed & registered under "call_py_seq", cell advances to wait_peer("w2").
                finish_child_turn(&agents, w1, "py-seq-final-1").await;

                let w2_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while agents
                    .ask(RegisteredConsumedCount {
                        caller: parent,
                        enclosing_call_id: "call_py_seq".into(),
                    })
                    .await
                    .unwrap()
                    < 1
                    || agents.ask(BlockingWaitCount).await.unwrap() < 1
                {
                    assert!(
                        tokio::time::Instant::now() < w2_deadline,
                        "python cell did not consume w1 and enter wait_peer(w2)"
                    );
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }

                // Cancel parent while the python cell is blocked on w2.
                agents
                    .ask(crate::Cancel {
                        session: parent,
                        keep: None,
                        scope: crate::CancelScope::default(),
                        reason: crate::CancelReason::default(),
                        hold_queue: false,
                    })
                    .await
                    .unwrap();

                // Released <message> for w1 must wake a follow-up turn automatically.
                tokio::time::timeout(Duration::from_secs(10), saw_followup.notified())
                    .await
                    .expect("released w1 final must wake parent follow-up turn");
                // Give a brief window to ensure no second duplicate wake fires.
                tokio::time::sleep(Duration::from_millis(150)).await;

                assert_eq!(
                    released_hits.load(Ordering::SeqCst),
                    1,
                    "w1's final must arrive exactly once as a released <message>"
                );
                assert_eq!(
                    tool_hits.load(Ordering::SeqCst),
                    0,
                    "cancelled python cell output must not carry w1's final"
                );
                assert_eq!(
                    calls.load(Ordering::SeqCst),
                    2,
                    "exactly one follow-up turn should run for the released w1 final"
                );
                assert_eq!(
                    agents
                        .ask(RegisteredConsumedCount {
                            caller: parent,
                            enclosing_call_id: "call_py_seq".into(),
                        })
                        .await
                        .unwrap(),
                    0
                );
                assert_eq!(agents.ask(BlockingWaitCount).await.unwrap(), 0);

                agents.kill();
                agents.wait_for_shutdown().await;
            })
            .await
            .expect("blocking_wait_peer_python_two_wait_cell_cancelled_releases_first_final_once timed out");
        });
    }

    /// BLOCKING 1 (normal completion): the same python-hosted two-wait cell
    /// completing normally stores its terminal output, deregisters both consumed
    /// exchanges, and releases neither as a `<message>`.
    #[test]
    fn blocking_wait_peer_python_two_wait_cell_completing_normally_releases_nothing() {
        crate::with_test_registry(async {
            tokio::time::timeout(Duration::from_secs(25), async {
                use std::sync::atomic::{AtomicUsize, Ordering};
                use wiremock::matchers::{method, path};
                use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

                let Some(pool) = crate::repl::test_pool(2).await else {
                    panic!(
                        "python worker required for blocking_wait_peer_python_two_wait_cell_completing_normally_releases_nothing"
                    );
                };

                struct PyOkProvider {
                    parent_key: String,
                    calls: Arc<AtomicUsize>,
                    saw_second: Arc<tokio::sync::Notify>,
                    saw_both_in_tool: Arc<std::sync::atomic::AtomicBool>,
                    released_any: Arc<std::sync::atomic::AtomicBool>,
                }

                impl Respond for PyOkProvider {
                    fn respond(&self, req: &Request) -> ResponseTemplate {
                        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                        let is_main = body["prompt_cache_key"].as_str()
                            == Some(self.parent_key.as_str())
                            && body["tools"].as_array().is_some_and(|t| !t.is_empty());
                        let chunk = |choices: serde_json::Value| {
                            json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": choices})
                        };
                        if !is_main {
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{"index": 0, "delta": {"role": "assistant", "content": "ok"}, "finish_reason": null}])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}}),
                            );
                            return ResponseTemplate::new(200)
                                .set_body_raw(sse, "text/event-stream");
                        }
                        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if n == 1 {
                            let args = json!({
                                "code": concat!(
                                    "r1 = await wait_peer(to='w1', until=['final'], timeout_secs=30)\n",
                                    "r2 = await wait_peer(to='w2', until=['final'], timeout_secs=30)\n",
                                    "print(r1, r2)\n"
                                )
                            });
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{
                                    "index": 0,
                                    "delta": {
                                        "role": "assistant",
                                        "tool_calls": [{
                                            "index": 0,
                                            "id": "call_py_ok",
                                            "type": "function",
                                            "function": {"name": "python", "arguments": args.to_string()}
                                        }]
                                    },
                                    "finish_reason": null
                                }])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "tool_calls"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}}),
                            );
                            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                        } else {
                            if let Some(msgs) = body["messages"].as_array() {
                                if msgs.iter().any(|m| {
                                    m["role"] == "tool"
                                        && m.to_string().contains("py-ok-final-1")
                                        && m.to_string().contains("py-ok-final-2")
                                }) {
                                    self.saw_both_in_tool.store(true, Ordering::SeqCst);
                                }
                                if msgs.iter().any(|m| {
                                    m["role"] == "user"
                                        && m["content"].as_str().is_some_and(|c| {
                                            c.contains("<message ")
                                                && (c.contains("py-ok-final-1")
                                                    || c.contains("py-ok-final-2"))
                                        })
                                }) {
                                    self.released_any.store(true, Ordering::SeqCst);
                                }
                            }
                            self.saw_second.notify_one();
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{"index": 0, "delta": {"role": "assistant", "content": "Both done."}, "finish_reason": null}])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 20, "completion_tokens": 3, "total_tokens": 23}}),
                            );
                            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                        }
                    }
                }

                crate::loop_::advisor_tests::clear_stale::<Agents>(AGENT_ACTOR);
                let reg_scratch = crate::test_dir("wait-peer-py-ok-reg");
                let reg_rt = runtime::Runtime::new(
                    figment::Figment::new(),
                    reg_scratch.path().to_path_buf(),
                );
                tools::registry::start(&reg_rt).await.unwrap();
                let reg = ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
                    .unwrap()
                    .unwrap();
                let _ = reg
                    .ask(tools::RegisterTool(Arc::new(crate::peers::WaitPeerTool)))
                    .await;

                let parent = SessionId::new();
                let calls = Arc::new(AtomicUsize::new(0));
                let saw_second = Arc::new(tokio::sync::Notify::new());
                let saw_both_in_tool = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let released_any = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let server = MockServer::start().await;
                Mock::given(method("POST"))
                    .and(path("/v1/chat/completions"))
                    .respond_with(PyOkProvider {
                        parent_key: parent.to_string(),
                        calls: calls.clone(),
                        saw_second: saw_second.clone(),
                        saw_both_in_tool: saw_both_in_tool.clone(),
                        released_any: released_any.clone(),
                    })
                    .mount(&server)
                    .await;

                let scratch = crate::test_dir("wait-peer-py-ok");
                let mut a = agents_on(scratch.path().to_path_buf(), None, true).await;
                a.pool = Some(pool);
                a.set_test_keyed(|p| p == "fake");
                a.test_auth()
                    .gateways
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(
                        "fake".into(),
                        crate::providers::Gateway {
                            base_url: format!("{}/v1/", server.uri()),
                            key: "k".into(),
                            runtime: None,
                            protocol: None,
                        },
                    );
                a.store
                    .create_session(parent, "fake/m", None, None, None)
                    .await
                    .unwrap();
                let w1 = attach_running_child(&mut a, parent, "w1").await;
                let w2 = attach_running_child(&mut a, parent, "w2").await;

                let store = a.store.clone();
                let rt = a.rt.clone();
                reg.ask(tools::InstallJournal(Arc::new(
                    crate::durability::journal::StoreJournal(Arc::new(store.clone())),
                )))
                .await
                .unwrap();
                let agents = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());
                agents.register(AGENT_ACTOR).unwrap();
                rt.subscribe::<Agents, AgentEvent>(&agents).await;

                agents
                    .ask(crate::SendInput {
                        session: Some(parent),
                        text: "Wait for w1 and w2 in python".into(),
                        files: Vec::new(),
                        delivery: crate::Delivery::default(),
                        id: None,
                        channel: None,
                        origin: Some(crate::InputOrigin::User),
                    })
                    .await
                    .unwrap();

                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while agents.ask(BlockingWaitCount).await.unwrap() < 1 {
                    assert!(tokio::time::Instant::now() < deadline);
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                finish_child_turn(&agents, w1, "py-ok-final-1").await;

                let w2_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while agents
                    .ask(RegisteredConsumedCount {
                        caller: parent,
                        enclosing_call_id: "call_py_ok".into(),
                    })
                    .await
                    .unwrap()
                    < 1
                    || agents.ask(BlockingWaitCount).await.unwrap() < 1
                {
                    assert!(tokio::time::Instant::now() < w2_deadline);
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                finish_child_turn(&agents, w2, "py-ok-final-2").await;

                tokio::time::timeout(Duration::from_secs(10), saw_second.notified())
                    .await
                    .expect("parent turn did not continue after python cell completed");
                tokio::time::sleep(Duration::from_millis(200)).await;

                assert!(
                    saw_both_in_tool.load(Ordering::SeqCst),
                    "completed python cell output must carry both finals"
                );
                assert!(
                    !released_any.load(Ordering::SeqCst),
                    "normal completion must not release either exchange as <message>"
                );
                assert_eq!(
                    calls.load(Ordering::SeqCst),
                    2,
                    "no extra follow-up wake turn should fire after normal completion"
                );
                assert_eq!(
                    agents
                        .ask(RegisteredConsumedCount {
                            caller: parent,
                            enclosing_call_id: "call_py_ok".into(),
                        })
                        .await
                        .unwrap(),
                    0,
                    "stored terminal cell must deregister both exchanges"
                );
                assert!(store.pending_exchanges(parent, 10).await.unwrap().is_empty());
                assert!(store.consumed_exchanges(parent).await.unwrap().is_empty());

                agents.kill();
                agents.wait_for_shutdown().await;
            })
            .await
            .expect("blocking_wait_peer_python_two_wait_cell_completing_normally_releases_nothing timed out");
        });
    }

    /// BLOCKING 1 (`asyncio.gather`): a python cell runs
    /// `asyncio.gather(wait_peer("w1"), wait_peer("w2"))`. `w1` returns while
    /// `w2` is still waiting inside `join_all`, then the user cancels. `w1`'s
    /// final must be released once as `<message>`.
    #[test]
    fn blocking_wait_peer_python_gather_one_returned_then_cancelled_releases_once() {
        crate::with_test_registry(async {
            tokio::time::timeout(Duration::from_secs(25), async {
                use std::sync::atomic::{AtomicUsize, Ordering};
                use wiremock::matchers::{method, path};
                use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

                let Some(pool) = crate::repl::test_pool(2).await else {
                    panic!(
                        "python worker required for blocking_wait_peer_python_gather_one_returned_then_cancelled_releases_once"
                    );
                };

                struct PyGatherProvider {
                    parent_key: String,
                    calls: Arc<AtomicUsize>,
                    saw_followup: Arc<tokio::sync::Notify>,
                    released_hits: Arc<AtomicUsize>,
                    tool_hits: Arc<AtomicUsize>,
                }

                impl Respond for PyGatherProvider {
                    fn respond(&self, req: &Request) -> ResponseTemplate {
                        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                        let is_main = body["prompt_cache_key"].as_str()
                            == Some(self.parent_key.as_str())
                            && body["tools"].as_array().is_some_and(|t| !t.is_empty());
                        let chunk = |choices: serde_json::Value| {
                            json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": choices})
                        };
                        if !is_main {
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{"index": 0, "delta": {"role": "assistant", "content": "ok"}, "finish_reason": null}])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}}),
                            );
                            return ResponseTemplate::new(200)
                                .set_body_raw(sse, "text/event-stream");
                        }
                        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if n == 1 {
                            let args = json!({
                                "code": concat!(
                                    "import asyncio\n",
                                    "r1, r2 = await asyncio.gather(\n",
                                    "    wait_peer(to='w1', until=['final'], timeout_secs=30),\n",
                                    "    wait_peer(to='w2', until=['final'], timeout_secs=30),\n",
                                    ")\n",
                                    "print(r1, r2)\n"
                                )
                            });
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{
                                    "index": 0,
                                    "delta": {
                                        "role": "assistant",
                                        "tool_calls": [{
                                            "index": 0,
                                            "id": "call_py_gather",
                                            "type": "function",
                                            "function": {"name": "python", "arguments": args.to_string()}
                                        }]
                                    },
                                    "finish_reason": null
                                }])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "tool_calls"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}}),
                            );
                            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                        } else {
                            if let Some(msgs) = body["messages"].as_array() {
                                let rel = msgs
                                    .iter()
                                    .filter(|m| {
                                        m["role"] == "user"
                                            && m["content"].as_str().is_some_and(|c| {
                                                c.contains("<message ")
                                                    && c.contains("py-gather-final-1")
                                            })
                                    })
                                    .count();
                                self.released_hits.store(rel, Ordering::SeqCst);
                                let tool = msgs
                                    .iter()
                                    .filter(|m| {
                                        m["role"] == "tool"
                                            && m.to_string().contains("py-gather-final-1")
                                    })
                                    .count();
                                self.tool_hits.store(tool, Ordering::SeqCst);
                            }
                            self.saw_followup.notify_one();
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{"index": 0, "delta": {"role": "assistant", "content": "Got gather final."}, "finish_reason": null}])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 20, "completion_tokens": 3, "total_tokens": 23}}),
                            );
                            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                        }
                    }
                }

                crate::loop_::advisor_tests::clear_stale::<Agents>(AGENT_ACTOR);
                let reg_scratch = crate::test_dir("wait-peer-py-gather-reg");
                let reg_rt = runtime::Runtime::new(
                    figment::Figment::new(),
                    reg_scratch.path().to_path_buf(),
                );
                tools::registry::start(&reg_rt).await.unwrap();
                let reg = ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
                    .unwrap()
                    .unwrap();
                let _ = reg
                    .ask(tools::RegisterTool(Arc::new(crate::peers::WaitPeerTool)))
                    .await;

                let parent = SessionId::new();
                let calls = Arc::new(AtomicUsize::new(0));
                let saw_followup = Arc::new(tokio::sync::Notify::new());
                let released_hits = Arc::new(AtomicUsize::new(0));
                let tool_hits = Arc::new(AtomicUsize::new(0));
                let server = MockServer::start().await;
                Mock::given(method("POST"))
                    .and(path("/v1/chat/completions"))
                    .respond_with(PyGatherProvider {
                        parent_key: parent.to_string(),
                        calls: calls.clone(),
                        saw_followup: saw_followup.clone(),
                        released_hits: released_hits.clone(),
                        tool_hits: tool_hits.clone(),
                    })
                    .mount(&server)
                    .await;

                let scratch = crate::test_dir("wait-peer-py-gather");
                let mut a = agents_on(scratch.path().to_path_buf(), None, true).await;
                a.pool = Some(pool);
                a.set_test_keyed(|p| p == "fake");
                a.test_auth()
                    .gateways
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(
                        "fake".into(),
                        crate::providers::Gateway {
                            base_url: format!("{}/v1/", server.uri()),
                            key: "k".into(),
                            runtime: None,
                            protocol: None,
                        },
                    );
                a.store
                    .create_session(parent, "fake/m", None, None, None)
                    .await
                    .unwrap();
                let w1 = attach_running_child(&mut a, parent, "w1").await;
                let _w2 = attach_running_child(&mut a, parent, "w2").await;

                let store = a.store.clone();
                let rt = a.rt.clone();
                reg.ask(tools::InstallJournal(Arc::new(
                    crate::durability::journal::StoreJournal(Arc::new(store.clone())),
                )))
                .await
                .unwrap();
                let agents = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());
                agents.register(AGENT_ACTOR).unwrap();
                rt.subscribe::<Agents, AgentEvent>(&agents).await;

                agents
                    .ask(crate::SendInput {
                        session: Some(parent),
                        text: "Gather w1 and w2 in python".into(),
                        files: Vec::new(),
                        delivery: crate::Delivery::default(),
                        id: None,
                        channel: None,
                        origin: Some(crate::InputOrigin::User),
                    })
                    .await
                    .unwrap();

                // Wait until both gather waits are live simultaneously.
                let both_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while agents.ask(BlockingWaitCount).await.unwrap() < 2 {
                    assert!(
                        tokio::time::Instant::now() < both_deadline,
                        "asyncio.gather did not register both wait_peer calls"
                    );
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }

                // w1 finishes while w2 remains blocked inside join_all.
                finish_child_turn(&agents, w1, "py-gather-final-1").await;

                let one_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                while agents
                    .ask(RegisteredConsumedCount {
                        caller: parent,
                        enclosing_call_id: "call_py_gather".into(),
                    })
                    .await
                    .unwrap()
                    < 1
                    || agents.ask(BlockingWaitCount).await.unwrap() != 1
                {
                    assert!(
                        tokio::time::Instant::now() < one_deadline,
                        "w1 did not finish while w2 stayed live"
                    );
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }

                // Cancel parent while gather is still awaiting w2.
                agents
                    .ask(crate::Cancel {
                        session: parent,
                        keep: None,
                        scope: crate::CancelScope::default(),
                        reason: crate::CancelReason::default(),
                        hold_queue: false,
                    })
                    .await
                    .unwrap();

                tokio::time::timeout(Duration::from_secs(10), saw_followup.notified())
                    .await
                    .expect("released gather w1 final must wake follow-up turn");
                tokio::time::sleep(Duration::from_millis(150)).await;

                assert_eq!(
                    released_hits.load(Ordering::SeqCst),
                    1,
                    "returned gather final must arrive exactly once as a released <message>"
                );
                assert_eq!(
                    tool_hits.load(Ordering::SeqCst),
                    0,
                    "cancelled python gather output must not carry w1's final"
                );
                assert_eq!(calls.load(Ordering::SeqCst), 2);
                assert_eq!(
                    agents
                        .ask(RegisteredConsumedCount {
                            caller: parent,
                            enclosing_call_id: "call_py_gather".into(),
                        })
                        .await
                        .unwrap(),
                    0
                );
                assert_eq!(agents.ask(BlockingWaitCount).await.unwrap(), 0);

                agents.kill();
                agents.wait_for_shutdown().await;
            })
            .await
            .expect("blocking_wait_peer_python_gather_one_returned_then_cancelled_releases_once timed out");
        });
    }

    /// BLOCKING 2: deterministic direct-path cancel race injected between
    /// `call_wait_peer` returning (guard disarmed) and `journal.call_finished`
    /// committing. `finish_batch` sees `Started`, records `"cancelled by user"`,
    /// and settles `(parent, call_id)` with `keep = false`, releasing the
    /// consumed exchange exactly once as `<message>`.
    #[test]
    fn blocking_wait_peer_direct_cancel_between_return_and_call_finished_releases_once() {
        crate::with_test_registry(async {
            tokio::time::timeout(Duration::from_secs(20), async {
                use futures::future::BoxFuture;
                use std::sync::atomic::{AtomicUsize, Ordering};
                use wiremock::matchers::{method, path};
                use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

                struct GatedJournal {
                    inner: crate::durability::journal::StoreJournal,
                    target_call_id: String,
                    entered: Arc<tokio::sync::Notify>,
                    proceed: Arc<tokio::sync::Notify>,
                }

                impl tools::Journal for GatedJournal {
                    fn call_started(
                        &self,
                        session: SessionId,
                        call_id: &str,
                    ) -> BoxFuture<'_, ()> {
                        self.inner.call_started(session, call_id)
                    }

                    fn call_finished(
                        &self,
                        session: SessionId,
                        call_id: &str,
                        out: &tools::ToolOutput,
                    ) -> BoxFuture<'_, ()> {
                        let call_id_owned = call_id.to_owned();
                        let out_owned = out.clone();
                        Box::pin(async move {
                            if call_id_owned == self.target_call_id {
                                self.entered.notify_one();
                                self.proceed.notified().await;
                            }
                            self.inner
                                .call_finished(session, &call_id_owned, &out_owned)
                                .await;
                        })
                    }

                    fn question(&self, q: tools::QuestionRow) -> BoxFuture<'_, ()> {
                        self.inner.question(q)
                    }

                    fn wait(
                        &self,
                        w: Option<tools::WaitRow>,
                        session: SessionId,
                        call_id: &str,
                    ) -> BoxFuture<'_, ()> {
                        self.inner.wait(w, session, call_id)
                    }

                    fn job(&self, j: tools::JobRow) -> BoxFuture<'_, ()> {
                        self.inner.job(j)
                    }

                    fn pty_screen(&self, s: tools::PtyScreenRow) -> BoxFuture<'_, ()> {
                        self.inner.pty_screen(s)
                    }
                }

                struct RaceProvider {
                    parent_key: String,
                    calls: Arc<AtomicUsize>,
                    saw_followup: Arc<tokio::sync::Notify>,
                    released_hits: Arc<AtomicUsize>,
                    tool_hits: Arc<AtomicUsize>,
                }

                impl Respond for RaceProvider {
                    fn respond(&self, req: &Request) -> ResponseTemplate {
                        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                        let is_main = body["prompt_cache_key"].as_str()
                            == Some(self.parent_key.as_str())
                            && body["tools"].as_array().is_some_and(|t| !t.is_empty());
                        let chunk = |choices: serde_json::Value| {
                            json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": choices})
                        };
                        if !is_main {
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{"index": 0, "delta": {"role": "assistant", "content": "ok"}, "finish_reason": null}])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}}),
                            );
                            return ResponseTemplate::new(200)
                                .set_body_raw(sse, "text/event-stream");
                        }
                        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if n == 1 {
                            let wait_args = json!({
                                "to": "kid",
                                "until": ["final"],
                                "timeout_secs": 30
                            });
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{
                                    "index": 0,
                                    "delta": {
                                        "role": "assistant",
                                        "tool_calls": [{
                                            "index": 0,
                                            "id": "call_wait_race",
                                            "type": "function",
                                            "function": {"name": "wait_peer", "arguments": wait_args.to_string()}
                                        }]
                                    },
                                    "finish_reason": null
                                }])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "tool_calls"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}}),
                            );
                            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                        } else {
                            if let Some(msgs) = body["messages"].as_array() {
                                let rel = msgs
                                    .iter()
                                    .filter(|m| {
                                        m["role"] == "user"
                                            && m["content"].as_str().is_some_and(|c| {
                                                c.contains("<message ")
                                                    && c.contains("race-final-99")
                                            })
                                    })
                                    .count();
                                self.released_hits.store(rel, Ordering::SeqCst);
                                let tool = msgs
                                    .iter()
                                    .filter(|m| {
                                        m["role"] == "tool"
                                            && m.to_string().contains("race-final-99")
                                    })
                                    .count();
                                self.tool_hits.store(tool, Ordering::SeqCst);
                            }
                            self.saw_followup.notify_one();
                            let sse = format!(
                                "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                                chunk(json!([{"index": 0, "delta": {"role": "assistant", "content": "Got race final."}, "finish_reason": null}])),
                                chunk(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])),
                                json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
                                "usage": {"prompt_tokens": 20, "completion_tokens": 3, "total_tokens": 23}}),
                            );
                            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                        }
                    }
                }

                crate::loop_::advisor_tests::clear_stale::<Agents>(AGENT_ACTOR);
                let reg_scratch = crate::test_dir("wait-peer-direct-race-reg");
                let reg_rt = runtime::Runtime::new(
                    figment::Figment::new(),
                    reg_scratch.path().to_path_buf(),
                );
                tools::registry::start(&reg_rt).await.unwrap();
                let reg = ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
                    .unwrap()
                    .unwrap();
                let _ = reg
                    .ask(tools::RegisterTool(Arc::new(crate::peers::WaitPeerTool)))
                    .await;

                let parent = SessionId::new();
                let calls = Arc::new(AtomicUsize::new(0));
                let saw_followup = Arc::new(tokio::sync::Notify::new());
                let released_hits = Arc::new(AtomicUsize::new(0));
                let tool_hits = Arc::new(AtomicUsize::new(0));
                let server = MockServer::start().await;
                Mock::given(method("POST"))
                    .and(path("/v1/chat/completions"))
                    .respond_with(RaceProvider {
                        parent_key: parent.to_string(),
                        calls: calls.clone(),
                        saw_followup: saw_followup.clone(),
                        released_hits: released_hits.clone(),
                        tool_hits: tool_hits.clone(),
                    })
                    .mount(&server)
                    .await;

                let scratch = crate::test_dir("wait-peer-direct-race");
                let mut a = agents_on(scratch.path().to_path_buf(), None, true).await;
                a.set_test_keyed(|p| p == "fake");
                a.test_auth()
                    .gateways
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(
                        "fake".into(),
                        crate::providers::Gateway {
                            base_url: format!("{}/v1/", server.uri()),
                            key: "k".into(),
                            runtime: None,
                            protocol: None,
                        },
                    );
                a.store
                    .create_session(parent, "fake/m", None, None, None)
                    .await
                    .unwrap();
                let child = attach_running_child(&mut a, parent, "kid").await;

                let store = a.store.clone();
                let rt = a.rt.clone();
                let journal_entered = Arc::new(tokio::sync::Notify::new());
                let journal_proceed = Arc::new(tokio::sync::Notify::new());
                reg.ask(tools::InstallJournal(Arc::new(GatedJournal {
                    inner: crate::durability::journal::StoreJournal(Arc::new(store.clone())),
                    target_call_id: "call_wait_race".into(),
                    entered: journal_entered.clone(),
                    proceed: journal_proceed.clone(),
                })))
                .await
                .unwrap();
                let agents = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());
                agents.register(AGENT_ACTOR).unwrap();
                rt.subscribe::<Agents, AgentEvent>(&agents).await;

                agents
                    .ask(crate::SendInput {
                        session: Some(parent),
                        text: "Direct wait race".into(),
                        files: Vec::new(),
                        delivery: crate::Delivery::default(),
                        id: None,
                        channel: None,
                        origin: Some(crate::InputOrigin::User),
                    })
                    .await
                    .unwrap();

                let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                while agents.ask(BlockingWaitCount).await.unwrap() < 1 {
                    assert!(tokio::time::Instant::now() < wait_deadline);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }

                // Child finishes -> call_wait_peer returns (guard disarmed) and pauses right
                // before StoreJournal::call_finished commits.
                finish_child_turn(&agents, child, "race-final-99").await;
                tokio::time::timeout(Duration::from_secs(5), journal_entered.notified())
                    .await
                    .expect("GatedJournal should pause before call_finished");

                // Verify we are deterministically inside the exact race window:
                // guard disarmed, exchange consumed, tool_calls row still 'started'.
                assert_eq!(agents.ask(BlockingWaitCount).await.unwrap(), 0);
                let row_state: Option<String> = sqlx::query_scalar(
                    "SELECT state FROM tool_calls WHERE session_id = ? AND call_id = ?",
                )
                .bind(parent.to_string())
                .bind("call_wait_race")
                .fetch_optional(store.pool())
                .await
                .unwrap();
                assert_eq!(row_state.as_deref(), Some("started"));

                // Inject cancel right in this window!
                agents
                    .ask(crate::Cancel {
                        session: parent,
                        keep: None,
                        scope: crate::CancelScope::default(),
                        reason: crate::CancelReason::default(),
                        hold_queue: false,
                    })
                    .await
                    .unwrap();

                // Wait until finish_batch marks call_wait_race skipped with "cancelled by user".
                let skipped_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                loop {
                    let st: Option<String> = sqlx::query_scalar(
                        "SELECT state FROM tool_calls WHERE session_id = ? AND call_id = ?",
                    )
                    .bind(parent.to_string())
                    .bind("call_wait_race")
                    .fetch_optional(store.pool())
                    .await
                    .unwrap();
                    if st.as_deref() == Some("skipped") {
                        break;
                    }
                    assert!(
                        tokio::time::Instant::now() < skipped_deadline,
                        "finish_batch did not mark call_wait_race skipped"
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }

                // Unblock the late call_finished (updates 0 rows).
                journal_proceed.notify_one();

                // The released <message> must arrive once at the follow-up turn.
                tokio::time::timeout(Duration::from_secs(5), saw_followup.notified())
                    .await
                    .expect("direct-path pre-journal cancel must release consumed final once");
                tokio::time::sleep(Duration::from_millis(150)).await;

                assert_eq!(
                    released_hits.load(Ordering::SeqCst),
                    1,
                    "race final must arrive exactly once as a released <message>"
                );
                assert_eq!(
                    tool_hits.load(Ordering::SeqCst),
                    0,
                    "skipped direct wait_peer must not carry final text in tool response"
                );
                assert_eq!(calls.load(Ordering::SeqCst), 2);
                assert_eq!(
                    agents
                        .ask(RegisteredConsumedCount {
                            caller: parent,
                            enclosing_call_id: "call_wait_race".into(),
                        })
                        .await
                        .unwrap(),
                    0
                );

                agents.kill();
                agents.wait_for_shutdown().await;
            })
            .await
            .expect("blocking_wait_peer_direct_cancel_between_return_and_call_finished_releases_once timed out");
        });
    }

    /// Single owner of release: `BlockingWaitGuard` (`ReleaseWaitedMessage`) and
    /// `Turn::finish_batch` (`SettleWaitedCall`) share one token in
    /// `consumed_by_call` and can never double-release (in either order) or
    /// release after `SettleWaitedCall { keep: true }`.
    #[tokio::test]
    async fn blocking_wait_peer_guard_drop_and_settle_waited_call_never_double_release() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let (scratch, agents, store, _rt, parent, child, _actor) = blocking_rig(true).await;

            // 1. SettleWaitedCall(keep=false) wins first, then late ReleaseWaitedMessage is a no-op.
            let agents_w1 = agents.clone();
            let dir1 = scratch.path().to_path_buf();
            let h1 = tokio::spawn(async move {
                crate::peers::call_wait_peer(
                    &agents_w1,
                    crate::peers::WaitPeerArgs {
                        to: "w1".into(),
                        until: vec!["final".into()],
                        timeout_secs: Some(5),
                    },
                    blocking_cx(&dir1, parent, "c-order-1"),
                )
                .await
                .unwrap()
            });
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while agents.ask(BlockingWaitCount).await.unwrap() < 1 {
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            finish_child_turn(&agents, child, "single-owner-1").await;
            let out1 = tokio::time::timeout(Duration::from_secs(2), h1)
                .await
                .unwrap()
                .unwrap();
            let ex1: Uuid = out1.structured.unwrap()["id"].as_str().unwrap().parse().unwrap();
            assert_eq!(
                agents
                    .ask(RegisteredConsumedCount {
                        caller: parent,
                        enclosing_call_id: "c-order-1".into(),
                    })
                    .await
                    .unwrap(),
                1
            );
            agents
                .ask(SettleWaitedCall {
                    caller: parent,
                    enclosing_call_id: "c-order-1".into(),
                    keep: false,
                })
                .await
                .unwrap();
            assert_eq!(
                agents
                    .ask(RegisteredConsumedCount {
                        caller: parent,
                        enclosing_call_id: "c-order-1".into(),
                    })
                    .await
                    .unwrap(),
                0
            );
            assert_exchange_released(&store, parent, ex1, "single-owner-1").await;
            // Sending a late ReleaseWaitedMessage after SettleWaitedCall already claimed
            // the token must be a no-op (at most one delivery in history / pending).
            agents
                .ask(ReleaseWaitedMessage {
                    caller: parent,
                    enclosing_call_id: "c-order-1".into(),
                    exchange_id: ex1,
                })
                .await
                .unwrap();
            let msgs = store.messages(parent).await.unwrap();
            let hits = msgs
                .iter()
                .filter(|(_, m)| format!("{m:?}").contains("single-owner-1"))
                .count();
            assert!(
                hits <= 1,
                "single-owner release must never duplicate delivery (hits={hits})"
            );

            // 2. ReleaseWaitedMessage wins first (e.g. BlockingWaitGuard::drop), then
            //    SettleWaitedCall(keep=false) is a no-op — tested on a fresh accepted final.
            let parent_key = format!("session:{parent}");
            let child_key = format!("session:{child}");
            let turn_a = TurnId::new();
            let accepted_a = store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &child_key,
                    recipient: &parent_key,
                    sender_session: Some(child),
                    recipient_session: Some(parent),
                    request_id: Some(&format!("result:{turn_a}")),
                    reply_to: None,
                    request_scope: None,
                    generation: 0,
                    body: "single-owner-guard-first",
                })
                .await
                .unwrap();
            let out_a = crate::peers::call_wait_peer(
                &agents,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec!["final".into()],
                    timeout_secs: Some(5),
                },
                blocking_cx(scratch.path(), parent, "c-order-guard-first"),
            )
            .await
            .unwrap();
            let s_a = out_a.structured.unwrap();
            assert_eq!(s_a["consumed_by_this_call"], true);
            let ex_a: Uuid = s_a["id"].as_str().unwrap().parse().unwrap();
            assert_eq!(ex_a, accepted_a.id);
            agents
                .ask(ReleaseWaitedMessage {
                    caller: parent,
                    enclosing_call_id: "c-order-guard-first".into(),
                    exchange_id: ex_a,
                })
                .await
                .unwrap();
            assert_eq!(
                agents
                    .ask(RegisteredConsumedCount {
                        caller: parent,
                        enclosing_call_id: "c-order-guard-first".into(),
                    })
                    .await
                    .unwrap(),
                0,
                "ReleaseWaitedMessage must claim the token from consumed_by_call"
            );
            assert_exchange_released(&store, parent, ex_a, "single-owner-guard-first").await;
            agents
                .ask(SettleWaitedCall {
                    caller: parent,
                    enclosing_call_id: "c-order-guard-first".into(),
                    keep: false,
                })
                .await
                .unwrap();
            let msgs_a = store.messages(parent).await.unwrap();
            let hits_a = msgs_a
                .iter()
                .filter(|(_, m)| format!("{m:?}").contains("single-owner-guard-first"))
                .count();
            assert!(
                hits_a <= 1,
                "SettleWaitedCall after ReleaseWaitedMessage must not duplicate delivery (hits={hits_a})"
            );

            // 3. SettleWaitedCall(keep=true) retires the token; subsequent ReleaseWaitedMessage is a no-op.
            let turn2 = TurnId::new();
            let accepted_2 = store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &child_key,
                    recipient: &parent_key,
                    sender_session: Some(child),
                    recipient_session: Some(parent),
                    request_id: Some(&format!("result:{turn2}")),
                    reply_to: None,
                    request_scope: None,
                    generation: 0,
                    body: "single-owner-2",
                })
                .await
                .unwrap();
            let out2 = crate::peers::call_wait_peer(
                &agents,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec!["final".into()],
                    timeout_secs: Some(5),
                },
                blocking_cx(scratch.path(), parent, "c-order-2b"),
            )
            .await
            .unwrap();
            let s2 = out2.structured.unwrap();
            assert_eq!(s2["consumed_by_this_call"], true);
            let ex2: Uuid = s2["id"].as_str().unwrap().parse().unwrap();
            assert_eq!(ex2, accepted_2.id);
            agents
                .ask(SettleWaitedCall {
                    caller: parent,
                    enclosing_call_id: "c-order-2b".into(),
                    keep: true,
                })
                .await
                .unwrap();
            assert_eq!(
                agents
                    .ask(RegisteredConsumedCount {
                        caller: parent,
                        enclosing_call_id: "c-order-2b".into(),
                    })
                    .await
                    .unwrap(),
                0
            );
            agents
                .ask(ReleaseWaitedMessage {
                    caller: parent,
                    enclosing_call_id: "c-order-2b".into(),
                    exchange_id: ex2,
                })
                .await
                .unwrap();
            assert_eq!(
                store.exchange_receipt(ex2).await.unwrap().unwrap().state,
                PeerMessageState::Consumed,
                "ReleaseWaitedMessage after SettleWaitedCall(keep=true) must not flip the exchange"
            );
        })
        .await
        .expect("blocking_wait_peer_guard_drop_and_settle_waited_call_never_double_release timed out");
    }

    /// Non-blocking 3: a re-read of a foreign-consumed exchange (whose journaled
    /// text starts with `"final id=..."` with `structured: None`) is never
    /// registered in `consumed_by_call` and must not be flipped back to `accepted`
    /// even when `SettleWaitedCall { keep: false }` runs (as on `batch_stored == false`).
    #[tokio::test]
    async fn blocking_wait_peer_batch_store_failure_cancel_does_not_flip_foreign_exchange() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let (scratch, agents, store, _rt, parent, child, _actor) = blocking_rig(true).await;
            let parent_key = format!("session:{parent}");
            let child_key = format!("session:{child}");

            // Create a child final already consumed by a foreign path (e.g. parent_answered).
            let turn = TurnId::new();
            let ex = store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &child_key,
                    recipient: &parent_key,
                    sender_session: Some(child),
                    recipient_session: Some(parent),
                    request_id: Some(&format!("result:{turn}")),
                    reply_to: None,
                    request_scope: None,
                    generation: 0,
                    body: "foreign final 33",
                })
                .await
                .unwrap();
            store
                .consume_exchange_direct(ex.id, parent, 0)
                .await
                .unwrap()
                .unwrap();
            agents
                .ask(AgentEvent::TurnFinished {
                    session: child,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: crate::Usage::default(),
                    context: 0,
                })
                .await
                .unwrap();

            // A wait_peer call re-reads the already-consumed final (`consumed_by_this_call == false`).
            let out = crate::peers::call_wait_peer(
                &agents,
                crate::peers::WaitPeerArgs {
                    to: "w1".into(),
                    until: vec!["final".into()],
                    timeout_secs: Some(5),
                },
                blocking_cx(scratch.path(), parent, "c-reread-store-fail"),
            )
            .await
            .unwrap();
            assert!(out.content.starts_with(&format!("final id={}", ex.id)));
            // Text-only journal representation (`structured: None`) must NOT claim ownership.
            let mut text_only = out.clone();
            text_only.structured = None;
            assert_eq!(crate::peers::consumed_exchange_id(&text_only), None);
            assert_eq!(
                agents
                    .ask(RegisteredConsumedCount {
                        caller: parent,
                        enclosing_call_id: "c-reread-store-fail".into(),
                    })
                    .await
                    .unwrap(),
                0
            );

            // Simulate `finish_batch` with `batch_stored == false` settling `keep = false`.
            agents
                .ask(SettleWaitedCall {
                    caller: parent,
                    enclosing_call_id: "c-reread-store-fail".into(),
                    keep: false,
                })
                .await
                .unwrap();
            assert_eq!(
                store.exchange_receipt(ex.id).await.unwrap().unwrap().state,
                PeerMessageState::Consumed,
                "foreign exchange must stay consumed on batch_stored=false cancel"
            );
            assert!(store.pending_exchanges(parent, 10).await.unwrap().is_empty());
        })
        .await
        .expect("blocking_wait_peer_batch_store_failure_cancel_does_not_flip_foreign_exchange timed out");
    }

    /// Non-blocking 4 & 5:
    /// - `answer_bound` wakes a live `wait_peer(replied:<request>)` directly and
    ///   marks the bound reply `consumed` without double-enqueueing.
    /// - `release_waited_message` checks route and policy revision BEFORE flipping
    ///   `consumed -> accepted`, so a policy revision bump leaves the exchange
    ///   untouched in `consumed` state.
    #[tokio::test]
    async fn blocking_wait_peer_answer_bound_settles_reply_wait_and_release_checks_revision_before_flip()
     {
        tokio::time::timeout(Duration::from_secs(15), async {
            // Part A (item 4): answer_bound wakes live wait_peer(replied:<req>).
            let mut rig = Rig::new().await;
            let (child, _actor) = rig.child("w1").await;
            rig.a.running.insert(child);
            rig.a.mirror(child).await;
            let parent_key = format!("session:{}", rig.parent);
            let child_key = format!("session:{child}");

            let req = rig
                .a
                .store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &parent_key,
                    recipient: &child_key,
                    sender_session: Some(rig.parent),
                    recipient_session: Some(child),
                    request_id: Some("bound-req-1"),
                    reply_to: None,
                    request_scope: None,
                    generation: 0,
                    body: "answer this bound turn",
                })
                .await
                .unwrap();
            let bound_turn = TurnId::new();
            rig.a.bound.insert((child, bound_turn), req.id);
            // Register an `await_reply` wait whose receiver has already dropped
            // (timed out under us), so `answer_bound` takes the `settle_reply_waits(..., true)`
            // arm and grants ownership to the live `wait_peer(replied:<req>)`.
            let route_gen = rig
                .a
                .communication
                .0
                .write()
                .route(rig.parent, child)
                .unwrap();
            let dropped_await_reply = rig
                .a
                .wait(rig.parent, child_key.clone(), req.id, route_gen)
                .unwrap();
            drop(dropped_await_reply);

            let outcome = rig
                .a
                .register_peer_message_wait(WaitPeerMessage {
                    session: rig.parent,
                    enclosing_call_id: "c-bound".into(),
                    to: "w1".into(),
                    conditions: vec![PeerMessageCondition::Replied(req.id)],
                })
                .await
                .unwrap();
            let mut rx = match outcome {
                PeerMessageWaitOutcome::Pending { rx, .. } => rx,
                PeerMessageWaitOutcome::Ready(r) => panic!("expected Pending, got {r:?}"),
            };

            let answered = rig
                .a
                .answer_bound(child, bound_turn, req.id, "bound reply 42")
                .await;
            assert_eq!(answered, Some(rig.parent));

            let res = rx
                .try_recv()
                .expect("answer_bound must settle live wait_peer(replied:<req>)");
            let reply_id = match res {
                PeerMessageWaitResult::Replied {
                    id,
                    reply_to,
                    text,
                    consumed_by_this_call,
                    ..
                } => {
                    assert_eq!(reply_to, req.id);
                    assert_eq!(text, "bound reply 42");
                    assert!(consumed_by_this_call);
                    id
                }
                other => panic!("expected Replied, got {other:?}"),
            };
            assert_eq!(
                rig.a
                    .store
                    .exchange_receipt(reply_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .state,
                PeerMessageState::Consumed
            );
            assert!(
                rig.a
                    .store
                    .pending_exchanges(rig.parent, 10)
                    .await
                    .unwrap()
                    .is_empty()
            );

            // Also verify co-waiting with a LIVE `await_reply` wakes `wait_peer`
            // early with `consumed_by_this_call == false` (no ownership).
            let req_live = rig
                .a
                .store
                .accept_exchange(&crate::store::communication::AcceptExchange {
                    sender: &parent_key,
                    recipient: &child_key,
                    sender_session: Some(rig.parent),
                    recipient_session: Some(child),
                    request_id: Some("bound-req-live"),
                    reply_to: None,
                    request_scope: None,
                    generation: 0,
                    body: "answer this live bound turn",
                })
                .await
                .unwrap();
            let bound_turn_live = TurnId::new();
            rig.a.bound.insert((child, bound_turn_live), req_live.id);
            let gen_live = rig
                .a
                .communication
                .0
                .write()
                .route(rig.parent, child)
                .unwrap();
            let live_await_reply = rig
                .a
                .wait(rig.parent, child_key.clone(), req_live.id, gen_live)
                .unwrap();
            let outcome_live = rig
                .a
                .register_peer_message_wait(WaitPeerMessage {
                    session: rig.parent,
                    enclosing_call_id: "c-bound-live".into(),
                    to: "w1".into(),
                    conditions: vec![PeerMessageCondition::Replied(req_live.id)],
                })
                .await
                .unwrap();
            let mut rx_live = match outcome_live {
                PeerMessageWaitOutcome::Pending { rx, .. } => rx,
                PeerMessageWaitOutcome::Ready(r) => panic!("expected Pending, got {r:?}"),
            };
            assert_eq!(
                rig.a
                    .answer_bound(child, bound_turn_live, req_live.id, "live bound reply")
                    .await,
                Some(rig.parent)
            );
            let _ = live_await_reply.await.unwrap();
            match rx_live
                .try_recv()
                .expect("co-waiting wait_peer must wake early on answer_bound")
            {
                PeerMessageWaitResult::Replied {
                    reply_to,
                    text,
                    consumed_by_this_call,
                    ..
                } => {
                    assert_eq!(reply_to, req_live.id);
                    assert_eq!(text, "live bound reply");
                    assert!(
                        !consumed_by_this_call,
                        "await_reply owns consumption so co-waiting wait_peer must not own release"
                    );
                }
                other => panic!("expected Replied, got {other:?}"),
            }

            // Part B (item 5): bump policy revision (off -> on) and verify
            // release_waited_message checks revision BEFORE flipping consumed -> accepted.
            rig.a.communication.0.write().set_global(false, "test");
            rig.a.communication.0.write().set_global(true, "test");
            rig.a.release_waited_message(rig.parent, reply_id).await;
            assert_eq!(
                rig.a
                    .store
                    .exchange_receipt(reply_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .state,
                PeerMessageState::Consumed,
                "release_waited_message must not flip consumed -> accepted when policy revision changed"
            );
            assert!(
                rig.a
                    .store
                    .pending_exchanges(rig.parent, 10)
                    .await
                    .unwrap()
                    .is_empty()
            );
        })
        .await
        .expect("blocking_wait_peer_answer_bound_settles_reply_wait_and_release_checks_revision_before_flip timed out");
    }
}
