use std::collections::{BTreeMap, HashMap, HashSet};

use crate as tasks;
use agent::Agents;
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use kameo::actor::{ActorRef, ReplyRecipient};
use rpc_core::{ASK_FAILED, Server, ask, send};
use runtime::SessionId;
use serde::{Deserialize, Serialize};
use sessionsync::rpc_support::RpcSessionMoveExt;
use tasks::rpc_support::{route_question, tasks_actor};
use tools::{
    AllowSecretsForSession, Answer, Approval, ApprovalId, AskId, Decision, PendingApprovals,
    Resolve, ResolveWithReason, ToolRegistry,
};

/// One item in a `resolve_approval_batch` request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ApprovalBatchDecision {
    /// Exact pending approval UUID to resolve.
    pub id: ApprovalId,
    /// `allow` or `deny`.
    pub decision: Decision,
    /// Optional owner-supplied reason (e.g. `"excluded by owner"`).
    #[serde(default)]
    pub reason: Option<String>,
}

/// Optional per-session secret-read remember grant sent alongside `resolve_approval_batch`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionSecretAllow {
    /// Root session of the session tree.
    pub root_session: SessionId,
    /// Canonical secret IDs to remember for secret reads this session.
    pub secret_ids: Vec<String>,
}

/// Result of `resolve_approval_batch`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ApprovalBatchResult {
    /// Approvals that were still pending and resolved by this call.
    pub resolved: Vec<ApprovalId>,
    /// Approvals that were already resolved, timed out, or unknown.
    pub already_resolved: Vec<ApprovalId>,
    /// Number of unique secret IDs remembered for the session (0 when `session_allow` is `null`).
    pub remembered_secrets: usize,
}

/// Hub RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(owner = "tasks", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait TasksHubApi {
    /// Answer a pending approval; `true` if it was still pending.
    #[method(name = "resolve_approval", with_extensions)]
    async fn resolve_approval(&self, id: ApprovalId, decision: Decision) -> RpcResult<bool>;
    /// Mesh-forwarded approval resolution carrying an optional owner-supplied reason (used when
    /// `resolve_approval_batch` routes an item whose owning session lives on another engine).
    /// Requires the [`agent::rpc_forward::Forwarded`] marker (`UNAUTHORIZED` otherwise).
    #[method(name = "resolve_approval_with_reason", with_extensions)]
    #[rpc_audience("mesh")]
    async fn resolve_approval_with_reason(
        &self,
        id: ApprovalId,
        decision: Decision,
        reason: Option<String>,
    ) -> RpcResult<bool>;
    /// Answer a batch of pending approvals by exact ID, optionally remembering selected secret
    /// reads for the root session (owner press required unconditionally).
    #[method(name = "resolve_approval_batch", with_extensions)]
    async fn resolve_approval_batch(
        &self,
        decisions: Vec<ApprovalBatchDecision>,
        session_allow: Option<SessionSecretAllow>,
    ) -> RpcResult<ApprovalBatchResult>;
    /// Answer a pending `ask_user`: one answer per question, or `None` to
    /// dismiss the set, which also cancels the turn. `true` if it was still pending.
    #[method(name = "answer_ask", with_extensions)]
    async fn answer_ask(&self, id: AskId, answers: Option<Vec<Answer>>) -> RpcResult<bool>;
    /// 182 D10: the task lives on engine `to` (a mesh id) from now on — only its desk works it there.
    /// `to` must be online and have the task's agent (theuth is everywhere); a done or cancelled
    /// task does not move. A live work session of its checkout owned here moves first
    /// (`session_move`); that move's refusal refuses this one. Off an offline home the move
    /// lands here at once and replicates when that engine returns.
    #[method(name = "task_move_home", with_extensions)]
    async fn task_move_home(&self, id: String, to: String) -> RpcResult<tasks::Task>;
    /// 182 D9 "Move them to <this engine>": every task waiting on the offline engine `from`
    /// moves to this engine; the ones whose agent is not here are named in `refused`.
    #[method(name = "task_move_home_waiting", with_extensions)]
    async fn task_move_home_waiting(&self, from: String) -> RpcResult<tasks::MovedHome>;
    /// Create an item (the level above tasks). Creating one named `"Upkeep"` returns or
    /// auto-creates the project's built-in Upkeep item.
    #[method(name = "item_create", with_extensions)]
    async fn item_create(&self, input: tasks::ItemCreate) -> RpcResult<tasks::Item>;
    /// Patch an item's editable fields (`name`, `outcome`, `owner`, `project`, `task_order`).
    /// Status is computed and never set by hand.
    #[method(name = "item_update", with_extensions)]
    async fn item_update(&self, id: String, patch: tasks::ItemPatch) -> RpcResult<tasks::Item>;
    /// List hydrated items matching `filter` (computed status, counts, `waiting_on_you`,
    /// `depends_on`, `blocks`, `cross_item_edges`, ordered `tasks`).
    #[method(name = "item_list")]
    async fn item_list(&self, filter: tasks::ItemFilter) -> RpcResult<Vec<tasks::Item>>;
    /// Read one hydrated item including its ordered `tasks`, counts, `waiting_on_you`,
    /// `depends_on`, `blocks`, `cross_item_edges`, and item-level `events`. Accepts an item UUID,
    /// key (`T-7`), alias, or unique ≥8-char UUID prefix.
    #[method(name = "item_get")]
    async fn item_get(&self, id: String) -> RpcResult<tasks::Item>;
    /// Batch-resolve candidate human-readable task/item keys (e.g. `T-412`, `T-I7`, or moved
    /// aliases) for UI linkification. Unknown keys are omitted from the returned map.
    #[method(name = "resolve_task_keys")]
    async fn resolve_task_keys(
        &self,
        keys: Vec<String>,
    ) -> RpcResult<BTreeMap<String, tasks::ResolvedKey>>;
}

#[async_trait]
impl TasksHubApiServer for Server {
    async fn resolve_approval(
        &self,
        ext: &Extensions,
        id: ApprovalId,
        decision: Decision,
    ) -> RpcResult<bool> {
        if let Some(r) = route_question(ext, &id.0, "resolve_approval", (id, decision)).await? {
            return Ok(r);
        }
        let pending = ask::<Approval, _>(tools::APPROVAL_ACTOR, Resolve { id, decision }).await?;
        // 130 E4: the receipt the companion reads back (`activity_list`).
        if pending {
            let what = match decision {
                Decision::Allow => "allowed",
                Decision::Deny => "denied",
            };
            tasks::activity::record(
                &self.rt,
                tasks::activity::ActivityKind::ApprovalResolved,
                &rpc_core::Client::actor(ext),
                &id.0.to_string(),
                format!("{what} approval {}", id.0),
            )
            .await;
        }
        Ok(pending)
    }

    async fn resolve_approval_with_reason(
        &self,
        ext: &Extensions,
        id: ApprovalId,
        decision: Decision,
        reason: Option<String>,
    ) -> RpcResult<bool> {
        if ext.get::<agent::rpc_forward::Forwarded>().is_none() {
            return Err(ErrorObjectOwned::owned(
                rpc_core::UNAUTHORIZED,
                "resolve_approval_with_reason is mesh-internal",
                None::<()>,
            ));
        }
        let approval_ref = ActorRef::<Approval>::lookup(tools::APPROVAL_ACTOR)
            .ok()
            .flatten()
            .ok_or_else(|| {
                ErrorObjectOwned::owned(
                    rpc_core::NOT_RUNNING,
                    "approval service unavailable",
                    None::<()>,
                )
            })?;
        resolve_with_reason_on(&self.rt, ext, &approval_ref, id, decision, reason).await
    }

    async fn resolve_approval_batch(
        &self,
        ext: &Extensions,
        decisions: Vec<ApprovalBatchDecision>,
        session_allow: Option<SessionSecretAllow>,
    ) -> RpcResult<ApprovalBatchResult> {
        let approval_ref = ActorRef::<Approval>::lookup(tools::APPROVAL_ACTOR)
            .ok()
            .flatten()
            .ok_or_else(|| {
                ErrorObjectOwned::owned(
                    rpc_core::NOT_RUNNING,
                    "approval service unavailable",
                    None::<()>,
                )
            })?;
        let secrets_actor = ActorRef::<secrets::SecretsActor>::lookup(secrets::SECRETS_ACTOR)
            .ok()
            .flatten();
        let registry = ActorRef::<ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
            .ok()
            .flatten()
            .map(ActorRef::reply_recipient);
        resolve_batch_on(
            &self.rt,
            ext,
            &approval_ref,
            secrets_actor.as_ref(),
            registry.as_ref(),
            decisions,
            session_allow,
            true,
        )
        .await
    }

    async fn answer_ask(
        &self,
        ext: &Extensions,
        id: AskId,
        answers: Option<Vec<Answer>>,
    ) -> RpcResult<bool> {
        if let Some(r) = route_question(ext, &id.0, "answer_ask", (id, &answers)).await? {
            return Ok(r);
        }
        let what = if answers.is_some() {
            "answered"
        } else {
            "dismissed"
        };
        let pending = agent::answer_ask(id, answers)
            .await
            .map_err(|e| ErrorObjectOwned::owned(ASK_FAILED, e.to_string(), None::<()>))?;
        if pending {
            tasks::activity::record(
                &self.rt,
                tasks::activity::ActivityKind::AskAnswered,
                &rpc_core::Client::actor(ext),
                &id.0.to_string(),
                format!("{what} question {}", id.0),
            )
            .await;
        }
        Ok(pending)
    }

    async fn task_move_home(
        &self,
        ext: &Extensions,
        id: String,
        to: String,
    ) -> RpcResult<tasks::Task> {
        let task = send(&tasks_actor()?, tasks::GetTask(tasks::TaskId(id.clone()))).await?;
        let actor = rpc_core::Client::actor(ext);
        let m = |check_only, session_moved| tasks::MoveHome {
            id: task.id.clone(),
            to: to.clone(),
            actor: actor.clone(),
            session: None,
            check_only,
            session_moved,
        };
        // 182 S4: the move is checked before anything moves — a refused move
        // never leaves its session on the other machine.
        send(&tasks_actor()?, m(true, false)).await?;
        // 182 D10: a live work session of its checkout, owned here, moves first (181) so
        // it continues there; its refusal (a paused tree, the target refusing) refuses
        // the task's move. A desk or harness session stays: it is this engine's.
        let mut session_moved = false;
        if let Some(c) = task.checkout.as_ref().filter(|c| !c.orphaned)
            && let Ok(session) = c.session.parse::<SessionId>()
        {
            let store = ask::<Agents, _>(agent::AGENT_ACTOR, agent::DurableStore).await?;
            let me = store.engine().to_owned();
            let owned_here = to != me
                && matches!(store.fence(session).await, Ok(Some((_, owner))) if owner == me);
            let movable = owned_here
                && store
                    .session(session)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|s| s.desk.is_none() && s.agent.is_none());
            if movable {
                RpcSessionMoveExt::session_move(self, ext, session, to.clone()).await?;
                session_moved = true;
            }
        }
        send(&tasks_actor()?, m(false, session_moved)).await
    }

    async fn task_move_home_waiting(
        &self,
        ext: &Extensions,
        from: String,
    ) -> RpcResult<tasks::MovedHome> {
        let store = ask::<Agents, _>(agent::AGENT_ACTOR, agent::DurableStore).await?;
        let m = tasks::MoveWaiting {
            from,
            to: store.engine().to_owned(),
            actor: rpc_core::Client::actor(ext),
        };
        send(&tasks_actor()?, m).await
    }

    async fn item_create(
        &self,
        ext: &Extensions,
        input: tasks::ItemCreate,
    ) -> RpcResult<tasks::Item> {
        let m = tasks::CreateItem {
            input,
            actor: rpc_core::Client::actor(ext),
        };
        send(&tasks_actor()?, m).await
    }

    async fn item_update(
        &self,
        ext: &Extensions,
        id: String,
        patch: tasks::ItemPatch,
    ) -> RpcResult<tasks::Item> {
        let m = tasks::UpdateItem {
            id: tasks::ItemId(id),
            patch,
            actor: rpc_core::Client::actor(ext),
        };
        send(&tasks_actor()?, m).await
    }

    async fn item_list(&self, filter: tasks::ItemFilter) -> RpcResult<Vec<tasks::Item>> {
        send(&tasks_actor()?, tasks::ListItems(filter)).await
    }

    async fn item_get(&self, id: String) -> RpcResult<tasks::Item> {
        send(&tasks_actor()?, tasks::GetItem(tasks::ItemId(id))).await
    }

    async fn resolve_task_keys(
        &self,
        keys: Vec<String>,
    ) -> RpcResult<BTreeMap<String, tasks::ResolvedKey>> {
        send(&tasks_actor()?, tasks::ResolveKeys(keys)).await
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(TasksHubApiServer::into_rpc(server), rpc_descriptors())
        .expect("tasks RPC descriptors")
}

async fn resolve_with_reason_on(
    rt: &runtime::Runtime,
    ext: &Extensions,
    approval_ref: &ActorRef<Approval>,
    id: ApprovalId,
    decision: Decision,
    reason: Option<String>,
) -> RpcResult<bool> {
    if ext.get::<agent::rpc_forward::Forwarded>().is_none() {
        return Err(ErrorObjectOwned::owned(
            rpc_core::UNAUTHORIZED,
            "resolve_approval_with_reason is mesh-internal",
            None::<()>,
        ));
    }
    let pending = send(
        approval_ref,
        ResolveWithReason {
            id,
            decision,
            reason,
        },
    )
    .await?;
    if pending {
        let what = match decision {
            Decision::Allow => "allowed",
            Decision::Deny => "denied",
        };
        tasks::activity::record(
            rt,
            tasks::activity::ActivityKind::ApprovalResolved,
            &rpc_core::Client::actor(ext),
            &id.0.to_string(),
            format!("{what} approval {}", id.0),
        )
        .await;
    }
    Ok(pending)
}

async fn route_batch_decision(
    ext: &Extensions,
    d: &ApprovalBatchDecision,
) -> RpcResult<Option<bool>> {
    if d.reason.is_some() {
        match route_question::<bool>(
            ext,
            &d.id.0,
            "resolve_approval_with_reason",
            (d.id, d.decision, d.reason.as_deref()),
        )
        .await
        {
            Ok(r) => return Ok(r),
            Err(e) if e.code() == agent::rpc_forward::PEER_UNSUPPORTED_CODE => {
                // Older peer without `resolve_approval_with_reason`: fall back to `resolve_approval`.
            }
            Err(e) => return Err(e),
        }
    }
    route_question(ext, &d.id.0, "resolve_approval", (d.id, d.decision)).await
}

#[allow(clippy::too_many_arguments)]
async fn resolve_batch_on(
    rt: &runtime::Runtime,
    ext: &Extensions,
    approval_ref: &ActorRef<Approval>,
    secrets_actor: Option<&ActorRef<secrets::SecretsActor>>,
    registry: Option<&ReplyRecipient<AllowSecretsForSession, usize>>,
    decisions: Vec<ApprovalBatchDecision>,
    session_allow: Option<SessionSecretAllow>,
    allow_routing: bool,
) -> RpcResult<ApprovalBatchResult> {
    if !secrets::rpc::human_press(ext) {
        return Err(ErrorObjectOwned::owned(
            rpc_core::UNAUTHORIZED,
            "resolving an approval batch requires the owner's press",
            None::<()>,
        ));
    }

    if session_allow.is_some() {
        let secrets_actor = secrets_actor.ok_or_else(|| {
            ErrorObjectOwned::owned(
                rpc_core::NOT_RUNNING,
                "secrets service unavailable",
                None::<()>,
            )
        })?;
        let ux = send(secrets_actor, secrets::connections::GetSecretUxSettings).await?;
        if !ux.allow_session_remember {
            return Err(ErrorObjectOwned::owned(
                ASK_FAILED,
                "remembering secrets for this session is turned off (Settings › Security › Secrets)",
                None::<()>,
            ));
        }
        if registry.is_none() {
            return Err(ErrorObjectOwned::owned(
                rpc_core::NOT_RUNNING,
                "tool registry unavailable",
                None::<()>,
            ));
        }
    }

    let has_allow = decisions.iter().any(|d| d.decision == Decision::Allow);
    // Snapshot pending secret reads before resolving so `session_allow` only remembers secrets
    // actually read by calls that were allowed and resolved by this batch.
    let pending_meta: HashMap<ApprovalId, (Option<SessionId>, HashSet<String>)> =
        if session_allow.is_some() && has_allow {
            send(approval_ref, PendingApprovals)
                .await?
                .into_iter()
                .map(|p| {
                    let root = p.root_session.or(Some(p.session));
                    let ids: HashSet<String> = p.secret_reads.into_iter().map(|r| r.id).collect();
                    (p.id, (root, ids))
                })
                .collect()
        } else {
            HashMap::new()
        };

    let mut resolved = Vec::new();
    let mut already_resolved = Vec::new();
    let mut allowed_secret_ids: HashSet<String> = HashSet::new();
    let actor = rpc_core::Client::actor(ext);
    for d in decisions {
        let pending = if allow_routing && let Some(r) = route_batch_decision(ext, &d).await? {
            r
        } else {
            send(
                approval_ref,
                ResolveWithReason {
                    id: d.id,
                    decision: d.decision,
                    reason: d.reason.clone(),
                },
            )
            .await?
        };
        if pending {
            if d.decision == Decision::Allow
                && let Some(allow) = session_allow.as_ref()
                && let Some((root, ids)) = pending_meta.get(&d.id)
                && root.is_none_or(|r| r == allow.root_session)
            {
                allowed_secret_ids.extend(ids.iter().cloned());
            }
            let what = match d.decision {
                Decision::Allow => "allowed",
                Decision::Deny => "denied",
            };
            tasks::activity::record(
                rt,
                tasks::activity::ActivityKind::ApprovalResolved,
                &actor,
                &d.id.0.to_string(),
                format!("{what} approval {}", d.id.0),
            )
            .await;
            resolved.push(d.id);
        } else {
            already_resolved.push(d.id);
        }
    }

    let remembered_secrets = if let Some(allow) = session_allow
        && !allowed_secret_ids.is_empty()
    {
        let reg = registry.ok_or_else(|| {
            ErrorObjectOwned::owned(
                rpc_core::NOT_RUNNING,
                "tool registry unavailable",
                None::<()>,
            )
        })?;
        let filtered_ids: Vec<String> = allow
            .secret_ids
            .into_iter()
            .filter_map(|id| {
                let trimmed = id.trim();
                allowed_secret_ids
                    .contains(trimmed)
                    .then(|| trimmed.to_owned())
            })
            .collect();
        if filtered_ids.is_empty() {
            0
        } else {
            reg.ask(AllowSecretsForSession {
                root_session: allow.root_session,
                secret_ids: filtered_ids,
            })
            .await
            .map_err(|e| ErrorObjectOwned::owned(ASK_FAILED, e.to_string(), None::<()>))?
        }
    } else {
        0
    };

    Ok(ApprovalBatchResult {
        resolved,
        already_resolved,
        remembered_secrets,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use kameo::actor::Spawn;
    use tools::approval::{PendingApprovals, RequestApproval, RequestHumanOnly};

    use super::*;

    fn req(session: SessionId, tool: &str) -> RequestApproval {
        RequestApproval {
            session,
            tool: tool.into(),
            args: serde_json::json!({}),
            risk: tools::Risk::ReadOnly,
            call_id: None,
            always_ask: None,
            secret_reads: vec![tools::secrets::SecretReadRef {
                id: "vault:prod.db".into(),
                label: "prod.db".into(),
                source: tools::secrets::SecretSourceKind::Vault,
                conn: None,
            }],
            root_session: Some(session),
        }
    }

    #[tokio::test]
    async fn resolve_batch_approves_and_denies_exact_ids_and_enforces_press() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(30)));
        let vault = Arc::new(
            secrets::Vault::open(dir.path(), secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let secrets_actor = secrets::SecretsActor::spawn(secrets::SecretsActor::new(
            vault,
            rt.clone(),
            Duration::from_secs(30),
        ));
        let session = SessionId::new();

        let h1 = tokio::spawn({
            let a = approval.clone();
            async move { a.ask(req(session, "secret_show")).await.unwrap() }
        });
        let h2 = tokio::spawn({
            let a = approval.clone();
            async move { a.ask(req(session, "shell")).await.unwrap() }
        });
        let h3 = tokio::spawn({
            let a = approval.clone();
            async move {
                a.ask(RequestHumanOnly(req(session, "share_publish")))
                    .await
                    .unwrap()
            }
        });

        let pending = loop {
            let p = approval.ask(PendingApprovals).await.unwrap();
            if p.len() == 3 {
                break p;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let id_show = pending.iter().find(|p| p.tool == "secret_show").unwrap().id;
        let id_shell = pending.iter().find(|p| p.tool == "shell").unwrap().id;
        let id_human = pending
            .iter()
            .find(|p| p.tool == "share_publish")
            .unwrap()
            .id;
        let id_unknown = ApprovalId(uuid::Uuid::now_v7());

        // Internal peer is unconditionally refused — even for an ordinary approval without
        // human_only or session_allow.
        let mut internal_ext = Extensions::new();
        internal_ext.insert(rpc_core::RpcPeer::internal());
        let err_ordinary = resolve_batch_on(
            &rt,
            &internal_ext,
            &approval,
            Some(&secrets_actor),
            None,
            vec![ApprovalBatchDecision {
                id: id_show,
                decision: Decision::Allow,
                reason: None,
            }],
            None,
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err_ordinary.code(), rpc_core::UNAUTHORIZED);
        // Empty extensions (no peer) also refused.
        let err_empty = resolve_batch_on(
            &rt,
            &Extensions::new(),
            &approval,
            Some(&secrets_actor),
            None,
            vec![ApprovalBatchDecision {
                id: id_show,
                decision: Decision::Allow,
                reason: None,
            }],
            None,
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err_empty.code(), rpc_core::UNAUTHORIZED);

        let err = resolve_batch_on(
            &rt,
            &internal_ext,
            &approval,
            Some(&secrets_actor),
            None,
            vec![ApprovalBatchDecision {
                id: id_human,
                decision: Decision::Allow,
                reason: None,
            }],
            None,
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), rpc_core::UNAUTHORIZED);

        let err2 = resolve_batch_on(
            &rt,
            &internal_ext,
            &approval,
            Some(&secrets_actor),
            None,
            vec![],
            Some(SessionSecretAllow {
                root_session: session,
                secret_ids: vec!["vault:prod.db".into()],
            }),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err2.code(), rpc_core::UNAUTHORIZED);

        // Batch resolves ONLY the exact IDs passed (approves id_show, denies id_shell with reason,
        // reports id_unknown as already_resolved, leaves id_human untouched).
        let (owner_peer, _guard) = rpc_core::RpcPeer::open();
        let mut owner_ext = Extensions::new();
        owner_ext.insert(owner_peer);
        let res = resolve_batch_on(
            &rt,
            &owner_ext,
            &approval,
            Some(&secrets_actor),
            None,
            vec![
                ApprovalBatchDecision {
                    id: id_show,
                    decision: Decision::Allow,
                    reason: None,
                },
                ApprovalBatchDecision {
                    id: id_shell,
                    decision: Decision::Deny,
                    reason: Some("excluded by owner".into()),
                },
                ApprovalBatchDecision {
                    id: id_unknown,
                    decision: Decision::Allow,
                    reason: None,
                },
            ],
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(res.resolved, vec![id_show, id_shell]);
        assert_eq!(res.already_resolved, vec![id_unknown]);
        assert_eq!(res.remembered_secrets, 0);

        let r1 = h1.await.unwrap();
        assert_eq!(r1.decision, Decision::Allow);
        let r2 = h2.await.unwrap();
        assert_eq!(r2.decision, Decision::Deny);
        assert_eq!(r2.reason.as_deref(), Some("excluded by owner"));

        // id_human is still pending (was NOT in the batch)!
        let left = approval.ask(PendingApprovals).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, id_human);

        // Owner press can resolve id_human.
        let res2 = resolve_batch_on(
            &rt,
            &owner_ext,
            &approval,
            Some(&secrets_actor),
            None,
            vec![ApprovalBatchDecision {
                id: id_human,
                decision: Decision::Allow,
                reason: None,
            }],
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(res2.resolved, vec![id_human]);
        assert_eq!(h3.await.unwrap().decision, Decision::Allow);

        // session_allow fails closed when allow_session_remember is false.
        secrets_actor
            .ask(secrets::connections::SetSecretUxSetting {
                key: "allow_session_remember".into(),
                value: false.into(),
                dry_run: false,
            })
            .await
            .unwrap();
        let err3 = resolve_batch_on(
            &rt,
            &owner_ext,
            &approval,
            Some(&secrets_actor),
            None,
            vec![],
            Some(SessionSecretAllow {
                root_session: session,
                secret_ids: vec!["vault:prod.db".into()],
            }),
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err3.code(), ASK_FAILED);
    }

    #[tokio::test]
    async fn routed_resolve_with_reason_preserves_reason_and_requires_forwarded() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(30)));
        let session = SessionId::new();

        let h = tokio::spawn({
            let a = approval.clone();
            async move { a.ask(req(session, "shell")).await.unwrap() }
        });
        let id = loop {
            let p = approval.ask(PendingApprovals).await.unwrap();
            if let Some(first) = p.first() {
                break first.id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };

        // Without Forwarded marker: refused with UNAUTHORIZED (even for owner press).
        let (owner_peer, _guard) = rpc_core::RpcPeer::open();
        let mut non_fwd = Extensions::new();
        non_fwd.insert(owner_peer);
        let err = resolve_with_reason_on(
            &rt,
            &non_fwd,
            &approval,
            id,
            Decision::Deny,
            Some("excluded by owner".into()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), rpc_core::UNAUTHORIZED);

        // With Forwarded marker (as `forward::serve` attaches): resolves and preserves reason.
        let mut fwd = Extensions::new();
        fwd.insert(rpc_core::RpcPeer::internal());
        fwd.insert(agent::rpc_forward::Forwarded(replica::PeerId(
            "engine-a".into(),
        )));
        let pending = resolve_with_reason_on(
            &rt,
            &fwd,
            &approval,
            id,
            Decision::Deny,
            Some("excluded by owner".into()),
        )
        .await
        .unwrap();
        assert!(pending);
        let res = h.await.unwrap();
        assert_eq!(res.decision, Decision::Deny);
        assert_eq!(res.reason.as_deref(), Some("excluded by owner"));

        // Verify the JSON-RPC wire method rejects non-forwarded callers with UNAUTHORIZED
        // and accepts the exact tuple `(id, decision, reason)` that `route_batch_decision` sends.
        let server = Server::new(rt);
        let mut methods: jsonrpsee::Methods = TasksHubApiServer::into_rpc(server).into();
        let params =
            serde_json::to_string(&(id, Decision::Deny, Some("excluded by owner"))).unwrap();
        let wire_req = format!(
            r#"{{"jsonrpc":"2.0","method":"resolve_approval_with_reason","params":{params},"id":1}}"#
        );
        let (resp, _) = methods.raw_json_request(&wire_req, 1).await.unwrap();
        let v: serde_json::Value = serde_json::from_str(resp.get()).unwrap();
        assert_eq!(
            v["error"]["code"].as_i64(),
            Some(i64::from(rpc_core::UNAUTHORIZED))
        );

        methods
            .extensions_mut()
            .insert(rpc_core::RpcPeer::internal());
        methods
            .extensions_mut()
            .insert(agent::rpc_forward::Forwarded(replica::PeerId(
                "engine-a".into(),
            )));
        let (resp2, _) = methods.raw_json_request(&wire_req, 1).await.unwrap();
        let v2: serde_json::Value = serde_json::from_str(resp2.get()).unwrap();
        // Params deserialized cleanly and passed the Forwarded gate (fails only on absent global actor).
        assert_ne!(
            v2["error"]["code"].as_i64(),
            Some(i64::from(rpc_core::UNAUTHORIZED)),
            "{v2}"
        );
        assert_ne!(
            v2["error"]["code"].as_i64(),
            Some(-32602),
            "invalid params: {v2}"
        );
    }

    #[tokio::test]
    async fn session_allow_applies_only_when_allowed_and_only_for_allowed_calls_secrets() {
        type RememberedLog = Arc<std::sync::Mutex<Vec<(SessionId, Vec<String>)>>>;

        #[derive(kameo::Actor, Default)]
        struct RememberSink(RememberedLog);

        impl kameo::message::Message<AllowSecretsForSession> for RememberSink {
            type Reply = usize;

            async fn handle(
                &mut self,
                m: AllowSecretsForSession,
                _: &mut kameo::message::Context<Self, Self::Reply>,
            ) -> usize {
                let n = m.secret_ids.len();
                self.0.lock().unwrap().push((m.root_session, m.secret_ids));
                n
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = RememberSink::spawn(RememberSink(Arc::clone(&recorded)));
        let reg = sink.reply_recipient();
        let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(30)));
        let vault = Arc::new(
            secrets::Vault::open(dir.path(), secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let secrets_actor = secrets::SecretsActor::spawn(secrets::SecretsActor::new(
            vault,
            rt.clone(),
            Duration::from_secs(30),
        ));
        let session = SessionId::new();
        let (owner_peer, _guard) = rpc_core::RpcPeer::open();
        let mut owner_ext = Extensions::new();
        owner_ext.insert(owner_peer);

        let make_req = move |secret: &str| RequestApproval {
            session,
            tool: "secret_show".into(),
            args: serde_json::json!({"ref": secret}),
            risk: tools::Risk::Mutating,
            call_id: None,
            always_ask: None,
            secret_reads: vec![tools::secrets::SecretReadRef {
                id: format!("vault:{secret}"),
                label: secret.into(),
                source: tools::secrets::SecretSourceKind::Vault,
                conn: None,
            }],
            root_session: Some(session),
        };

        // 1. All-Deny batch with session_allow must remember 0 secrets.
        let h_deny = tokio::spawn({
            let a = approval.clone();
            async move { a.ask(make_req("only.denied")).await.unwrap() }
        });
        let id_deny = loop {
            let p = approval.ask(PendingApprovals).await.unwrap();
            if let Some(first) = p.first() {
                break first.id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let deny_res = resolve_batch_on(
            &rt,
            &owner_ext,
            &approval,
            Some(&secrets_actor),
            Some(&reg),
            vec![ApprovalBatchDecision {
                id: id_deny,
                decision: Decision::Deny,
                reason: Some("excluded by owner".into()),
            }],
            Some(SessionSecretAllow {
                root_session: session,
                secret_ids: vec!["vault:only.denied".into()],
            }),
            false,
        )
        .await
        .unwrap();
        assert_eq!(deny_res.remembered_secrets, 0);
        assert_eq!(h_deny.await.unwrap().decision, Decision::Deny);

        // 2. Mixed Allow (alpha) + Deny (beta) with session_allow naming alpha, beta, and phantom:
        //    MUST remember ONLY alpha (1 secret).
        let h_a = tokio::spawn({
            let a = approval.clone();
            async move { a.ask(make_req("alpha")).await.unwrap() }
        });
        let h_b = tokio::spawn({
            let a = approval.clone();
            async move { a.ask(make_req("beta")).await.unwrap() }
        });
        let pending = loop {
            let p = approval.ask(PendingApprovals).await.unwrap();
            if p.len() == 2 {
                break p;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let id_a = pending
            .iter()
            .find(|p| p.secret_reads.iter().any(|s| s.id == "vault:alpha"))
            .unwrap()
            .id;
        let id_b = pending
            .iter()
            .find(|p| p.secret_reads.iter().any(|s| s.id == "vault:beta"))
            .unwrap()
            .id;

        let mix_res = resolve_batch_on(
            &rt,
            &owner_ext,
            &approval,
            Some(&secrets_actor),
            Some(&reg),
            vec![
                ApprovalBatchDecision {
                    id: id_a,
                    decision: Decision::Allow,
                    reason: None,
                },
                ApprovalBatchDecision {
                    id: id_b,
                    decision: Decision::Deny,
                    reason: Some("excluded by owner".into()),
                },
            ],
            Some(SessionSecretAllow {
                root_session: session,
                secret_ids: vec![
                    "vault:alpha".into(),
                    "vault:beta".into(),
                    "vault:phantom".into(),
                ],
            }),
            false,
        )
        .await
        .unwrap();
        assert_eq!(mix_res.resolved, vec![id_a, id_b]);
        assert_eq!(mix_res.remembered_secrets, 1);
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![(session, vec!["vault:alpha".to_owned()])]
        );
        assert_eq!(h_a.await.unwrap().decision, Decision::Allow);
        let rb = h_b.await.unwrap();
        assert_eq!(rb.decision, Decision::Deny);
        assert_eq!(rb.reason.as_deref(), Some("excluded by owner"));
    }
}
