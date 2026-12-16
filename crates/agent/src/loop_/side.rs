//! One non-streaming, no-tools, no-history request on a role model (57 §2
//! `SideCall`): the detached path the title turn always used, generalised so
//! `decision::escalate` (tier 2) and the §11 composer run the same way — outside
//! the session's turn, fenced on the session's `closed` token, accounted under
//! their own [`CallKind`] against the session (51 §6.1).

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use genai::chat::{ChatMessage, ChatStreamEvent, ReasoningEffort, StreamEnd};
use models::Resolved;
use uuid::Uuid;

use super::{Current, Frame, Reserved, Shared};
use crate::cost::{CallKind, CallStatus};
use crate::{ModelRole, SideReply, compact};

/// What a detached call needs from the session, cloned out of [`Shared`] so the
/// task owns it.
#[derive(Clone)]
pub(crate) struct Side {
    pub session: runtime::SessionId,
    pub turn: Option<runtime::TurnId>,
    pub store: crate::store::Store,
    pub rt: runtime::Runtime,
    pub closed: tokio_util::sync::CancellationToken,
    /// 136 §2.2: the session's money cap at the moment the call was asked for.
    pub budget: Option<crate::Budget>,
    /// Per-agent hourly model-call gate (245: enforced on side calls as well as rounds).
    pub limit_gate: Option<Arc<dyn crate::AgentLimitGate>>,
    /// 238 D3: parent desk session id when `session` is a parallel desk stream.
    pub stream_of: Option<runtime::SessionId>,
    client: genai::Client,
    auth: crate::supervisor::Auth,
    /// 177 R2-6: a title call (thinking off on a local server).
    short: bool,
    /// 194 D4e: the reasoning effort the call carries ([`Side::effort`]); `None` = no setting.
    effort: Option<ReasoningEffort>,
    /// Most reply tokens the call may spend ([`Side::cap`]); `None` = the model's budget.
    cap: Option<u32>,
}

/// 194: the side-call roles' own efforts — `agent.title_effort`,
/// `agent.vision_effort`, `agent.escalate_effort`, `agent.approval_effort`,
/// `voice.polish_effort`, `agent.knowledge_harvester_effort` —
/// live, one slot shared by the supervisor with every session; `None` = no setting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RoleEfforts {
    pub title: Option<String>,
    pub vision: Option<String>,
    pub escalate: Option<String>,
    pub approval: Option<String>,
    pub polish: Option<String>,
    pub knowledge_harvester: Option<String>,
}

/// 194 D4e: `effort` (a keyword or token budget) as `model`'s call sends it.
/// One the model does not take — or no known word — is dropped with a
/// warning, so a stale setting never 400s the call; `None` sends no setting.
pub(crate) fn checked_effort(model: &Resolved, effort: Option<&str>) -> Option<ReasoningEffort> {
    let e = effort?;
    if let Some(Err(why)) = model.model.as_ref().map(|m| m.validate_effort(e)) {
        tracing::warn!(model = %model.id, "side-call effort `{e}` dropped: {why}");
        return None;
    }
    let out = crate::effort_of(e);
    if out.is_none() && e != "default" {
        tracing::warn!(model = %model.id, "side-call effort `{e}` dropped: unknown effort");
    }
    out
}

impl Shared {
    /// The role's model and the effort of the setting that resolved it (194
    /// D4e): `Escalate` → escalate → title → session; `Title` → title →
    /// session; `Polish` → polish → title → session (153 §9.3); `Vision` → the
    /// fallback or an error; `Session` → the session's model (its resolution
    /// error, if any); `Named`/`NamedWithEffort` → the catalog. The effort is
    /// the answering setting's own; a session-model fallback carries none.
    pub(crate) fn role_model(
        &self,
        role: &ModelRole,
    ) -> Result<(Resolved, Option<String>), String> {
        let slot = |s: &std::sync::RwLock<Option<Resolved>>| {
            s.read().unwrap_or_else(|p| p.into_inner()).clone()
        };
        let session = || {
            let current = self.model.lock().unwrap_or_else(|p| p.into_inner());
            match &current.error {
                Some(e) => Err(format!("model: {e}")),
                None => Ok(current.model.clone()),
            }
        };
        let named = |id: &str| {
            self.catalog
                .resolve(id, &*crate::supervisor::configured(self.auth.clone()))
        };
        // 194 D4e: the effort follows the setting whose model answered.
        let efforts = self.role_efforts.read().clone();
        let own = |s: &std::sync::RwLock<Option<Resolved>>, effort: &Option<String>| {
            slot(s).map(|m| (m, effort.clone()))
        };
        let or_session = |picked: Option<(Resolved, Option<String>)>| match picked {
            Some(p) => Ok(p),
            None => session().map(|m| (m, None)),
        };
        match role {
            ModelRole::Escalate => or_session(
                own(&self.escalate_model, &efforts.escalate)
                    .or_else(|| own(&self.title_model, &efforts.title)),
            ),
            ModelRole::Approval => or_session(
                own(&self.approval_model, &efforts.approval)
                    .or_else(|| own(&self.title_model, &efforts.title)),
            ),
            ModelRole::Subagent => {
                let sub_effort = self
                    .subagent_effort
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();
                or_session(own(&self.subagent_model, &sub_effort))
            }
            ModelRole::Title => or_session(own(&self.title_model, &efforts.title)),
            ModelRole::Polish => or_session(
                own(&self.polish_model, &efforts.polish)
                    .or_else(|| own(&self.title_model, &efforts.title)),
            ),
            ModelRole::Vision => own(&self.vision_model, &efforts.vision)
                .ok_or_else(|| "no vision fallback model is set".to_owned()),
            ModelRole::Session => session().map(|m| (m, None)),
            ModelRole::Named(id) => named(id).map(|m| (m, None)),
            ModelRole::NamedWithEffort { model, effort } => {
                named(model).map(|m| (m, effort.clone()))
            }
        }
    }

    /// The knowledge harvester: `own` (the session's pick, with its own
    /// effort), else `agent.knowledge_harvester_model` with
    /// `agent.knowledge_harvester_effort`; `None` = the session's model (no
    /// override). A pick the catalog no longer resolves is skipped with a warning.
    pub(crate) fn knowledge_harvester_pick(
        &self,
        own: &crate::SessionKnowledgeHarvester,
    ) -> Option<(Resolved, Option<String>)> {
        if let Some(id) = &own.model {
            match self
                .catalog
                .resolve(id, &*crate::supervisor::configured(self.auth.clone()))
            {
                Ok(m) => return Some((m, own.effort.clone())),
                Err(e) => {
                    tracing::warn!(session = %self.id, "knowledge harvester {id}: {e}; using the default")
                }
            }
        }
        let global = self
            .knowledge_harvester_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()?;
        Some((global, self.role_efforts.read().knowledge_harvester.clone()))
    }

    /// Snapshot for a detached call attributed to `turn` (the running turn, or `None`).
    pub(crate) fn side(&self, turn: Option<runtime::TurnId>) -> Side {
        Side {
            session: self.id,
            turn,
            store: self.store.clone(),
            rt: self.rt.clone(),
            closed: self.closed.clone(),
            budget: self.budget.read().clone(),
            limit_gate: self.limit_gate.read().clone(),
            stream_of: self.stream_of,
            client: self.client.clone(),
            auth: self.auth.clone(),
            short: false,
            effort: None,
            cap: None,
        }
    }
}

impl Side {
    /// Construct a detached side-call handle for a Deck session (design doc 249 §8.2):
    /// no agent `Session` actor, no transcript, no context, no tools.
    pub(crate) fn for_deck(
        session: runtime::SessionId,
        store: crate::store::Store,
        rt: runtime::Runtime,
        limit_gate: Option<Arc<dyn crate::AgentLimitGate>>,
        client: genai::Client,
        auth: crate::supervisor::Auth,
    ) -> Self {
        let closed = rt.shutdown.clone();
        Self {
            session,
            turn: None,
            store,
            rt,
            closed,
            budget: None,
            limit_gate,
            stream_of: None,
            client,
            auth,
            short: false,
            effort: None,
            cap: None,
        }
    }

    /// 177 R2-6: mark the call a title — a short summary-style call that gets
    /// the thinking-off template kwargs on a local server.
    pub(crate) fn short(mut self, short: bool) -> Self {
        self.short = short;
        self
    }

    /// Cap the reply at `tokens` (never below an Anthropic thinking floor).
    pub(crate) fn cap(mut self, tokens: u32) -> Self {
        self.cap = Some(tokens);
        self
    }

    /// 194 D4e: carry `effort` on `model`'s call ([`checked_effort`]).
    pub(crate) fn effort(mut self, model: &Resolved, effort: Option<&str>) -> Self {
        self.effort = checked_effort(model, effort);
        self
    }

    /// One request: `system` + one user message, no tools, drained to the
    /// stream's `End`, reserved and settled as `kind` for this session. `Err`
    /// is the provider's message, `timed out` after `budget`, or `cancelled`
    /// when the session closed; the row is settled either way.
    pub(crate) async fn call(
        &self,
        model: Resolved,
        system: &str,
        user: String,
        budget: Duration,
        kind: CallKind,
    ) -> Result<SideReply, String> {
        self.call_cancellable(
            model,
            system,
            user,
            budget,
            kind,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
    }

    /// Like [`Self::call`], but also aborts immediately when `cancel` fires (freeing the in-flight
    /// HTTP stream and settling the reservation as `CallStatus::Cancelled`; design doc 239 §2.2).
    pub(crate) async fn call_cancellable(
        &self,
        model: Resolved,
        system: &str,
        user: String,
        budget: Duration,
        kind: CallKind,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<SideReply, String> {
        if cancel.is_cancelled() || self.closed.is_cancelled() {
            return Err("cancelled".to_owned());
        }
        // 245: enforce per-agent hourly model-call gate on side calls as well as rounds.
        let limit_lineage = if let Some(gate) = &self.limit_gate {
            let mut lineage = self
                .store
                .lineage(self.session)
                .await
                .map(|l| l.chain)
                .unwrap_or_else(|_| vec![self.session]);
            if let Some(desk) = self.stream_of
                && !lineage.contains(&desk)
            {
                lineage.push(desk);
            }
            if let crate::LimitDecision::Refuse(reason) =
                gate.check_model_call(self.session, &lineage).await
            {
                return Err(reason);
            }
            Some(lineage)
        } else {
            None
        };
        let mut current = Current::new(model, None, &self.client, &self.auth);
        current.effort = self.effort.clone();
        let transport = current.backend.transport(&current.model).await?;
        let message = ChatMessage::user(user);
        // 116: the reply budget from the model's own limits; no calibration here.
        let (window, output) = current
            .model
            .model
            .as_ref()
            .map_or((0, 0), |m| (m.limit.context, m.limit.output));
        let est = compact::est(&message).saturating_add((system.len() / 4) as u32);
        // 116: an effort on Anthropic floors the reply above its thinking budget.
        let floor = if self.effort.is_some() {
            current.reply_floor(transport)
        } else {
            0
        };
        let reply = compact::reply_budget(output, window, est, None, floor);
        let reply = match self.cap {
            Some(cap) if reply == 0 || reply > cap => cap.max(floor),
            _ => reply,
        };
        let frame = Frame {
            tools: &[],
            system,
            head: None,
            history: std::slice::from_ref(&message),
            trailer: None,
            vision: false,
            strip_reasoning: false,
            max_tokens: (reply > 0).then_some(reply),
        };
        // 177 E2 / R2-6: a title (a short summary-style call) to a local
        // OpenAI-protocol server thinks not, and so does any side call there
        // whose setting picked `off` (194): no effort keyword — genai's omlx
        // adapter turns even `Zero` into `enable_thinking: true` — and the
        // thinking-off kwargs. A picked level is sent as is; consult, advisor,
        // notebook insights, ask, polish and escalate otherwise keep the
        // model's thinking.
        let off = matches!(self.effort, Some(ReasoningEffort::Zero));
        let quiet = (off || (self.short && self.effort.is_none()))
            && current.backend.local_openai(&current.model);
        let effort = if quiet { None } else { self.effort.clone() };
        let (req, opts) = frame.request(transport, self.session, effort);
        let opts = if quiet {
            crate::backend::thinking_off(opts)
        } else {
            opts
        };
        let request_id = Uuid::now_v7().to_string();
        // 136 §2.2: a detached call under a budgeted owner is refused like a
        // round call (`budget exhausted: …`); its cost counts either way.
        let reserved = Reserved::open(
            &self.store,
            &self.rt,
            self.session,
            &request_id,
            0,
            self.turn,
            kind,
            &current.model,
            self.budget.as_ref(),
        )
        .await
        .map_err(|e| e.to_string())?;
        let started = Instant::now();
        let owner_session =
            crate::loop_::side_call_allowed_while_paused(kind).then_some(self.session);
        let call = async {
            let mut stream = current
                .backend
                .stream_with_owner(&current.model, req, &opts, self.session, owner_session)
                .await?;
            while let Some(ev) = stream.next().await {
                if let ChatStreamEvent::End(end) = ev? {
                    return Ok(end);
                }
            }
            Err::<StreamEnd, String>("stream ended without End event".into())
        };
        let outcome = tokio::select! {
            _ = self.closed.cancelled() => Err((CallStatus::Cancelled, "cancelled".to_owned())),
            _ = cancel.cancelled() => Err((CallStatus::Cancelled, "cancelled".to_owned())),
            r = tokio::time::timeout(budget, call) => match r {
                Ok(Ok(end)) => Ok(end),
                Ok(Err(e)) => Err((CallStatus::Failed, e)),
                Err(_) => Err((CallStatus::Failed, "timed out".to_owned())),
            },
        };
        let latency = started.elapsed();
        let (status, usage) = match &outcome {
            Ok(end) => (CallStatus::Settled, end.captured_usage.as_ref()),
            Err((status, _)) => (*status, None),
        };
        let priced = reserved.settle(status, usage, &current.model).await;
        let end = outcome.map_err(|(_, e)| e)?;
        let tokens = |n: Option<i32>| n.and_then(|n| u32::try_from(n).ok());
        let input_tokens = tokens(end.captured_usage.as_ref().and_then(|u| u.prompt_tokens));
        let output_tokens = tokens(
            end.captured_usage
                .as_ref()
                .and_then(|u| u.completion_tokens),
        );
        if let (Some(gate), Some(lineage)) = (&self.limit_gate, &limit_lineage) {
            let total = u64::from(input_tokens.unwrap_or(0))
                .saturating_add(u64::from(output_tokens.unwrap_or(0)));
            if total > 0 {
                gate.record_model_usage(self.session, lineage, total);
            }
        }
        Ok(SideReply {
            text: end.captured_texts().map(|t| t.concat()).unwrap_or_default(),
            model: current.model.id.clone(),
            input_tokens,
            output_tokens,
            latency,
            cost_nanos: priced.filter(|m| m.currency == "USD").map(|m| m.nanos),
            request_id: Some(request_id),
        })
    }
}
