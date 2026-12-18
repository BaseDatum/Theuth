//! The real [`AttentionSource`] and [`ActionSink`]: the attention actor, and the action
//! paths the Inbox buttons use — approval `Resolve`, `agent::answer_ask`, `task_decide`
//! (`AnswerDecision`), the review verdict (`MoveTask`), hire / decline, limit lift, attention
//! snooze / dismiss, and `OwnerSendInput` for talk-to-it. Nothing the screen cannot do.

use crate::ports::{ActionSink, AttentionSource, Polisher, SourceItem};
use kameo::Actor;
use kameo::actor::ActorRef;
use kameo::message::Message;
use roster::attention::{AttentionItem, AttentionKind, AttentionTarget};
use std::collections::HashMap;

/// Who the activity rows name for briefing actions.
pub const ACTOR: &str = "user@briefing";

fn actor<A: Actor>(name: &str) -> Result<ActorRef<A>, String> {
    ActorRef::<A>::lookup(name)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{name} is not running"))
}

async fn ask<A, M, T>(name: &str, m: M) -> Result<T, String>
where
    A: Actor + Message<M, Reply = Result<T, String>>,
    M: Send + 'static,
    T: Send + 'static,
{
    actor::<A>(name)?.ask(m).await.map_err(|e| e.to_string())
}

/// The attention view, with the approval's human-only / always-ask flags.
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveSource;

#[async_trait::async_trait]
impl AttentionSource for LiveSource {
    async fn list(&self) -> Result<Vec<SourceItem>, String> {
        let items: Vec<AttentionItem> = ask::<roster::attention::Attention, _, _>(
            roster::attention::ATTENTION_ACTOR,
            roster::attention::ListAttention,
        )
        .await?;
        let mut flags: HashMap<tools::approval::ApprovalId, &'static str> = HashMap::new();
        if items.iter().any(|i| i.approval.is_some())
            && let Ok(a) = actor::<tools::approval::Approval>(tools::APPROVAL_ACTOR)
            && let Ok(pending) = a.ask(tools::approval::PendingApprovals).await
        {
            for p in pending {
                if p.human_only {
                    flags.insert(p.id, "human_only");
                } else if p.always_ask {
                    flags.insert(p.id, "always_ask");
                }
            }
        }
        Ok(items
            .into_iter()
            .map(|item| SourceItem {
                screen_only: item
                    .approval
                    .and_then(|a| flags.get(&a))
                    .map(|s| (*s).to_owned()),
                item,
            })
            .collect())
    }
}

/// D8 polish over the existing side-model path (the one session titles, notebook titles and
/// dictation polish use): one `SideCall` on the title role — no tools, no history — charged to the
/// asking session as `CallKind::Polish`. The side-call path runs on a live native session, so an
/// item whose session is not live (or an external harness) fails and its template is spoken. The
/// engine bounds the call at 2 s; the validator decides whether the output is spoken. The side
/// call has no token or temperature knobs: the prompt asks for one or two sentences and the
/// validator enforces the word budget.
#[derive(Debug)]
pub struct TitlePolisher {
    /// The model that answered last (`title` until one has), for the briefing log.
    model: std::sync::Mutex<String>,
}

impl Default for TitlePolisher {
    fn default() -> Self {
        Self {
            model: std::sync::Mutex::new("title".to_owned()),
        }
    }
}

const POLISH_SYSTEM: &str = "You smooth one item of a spoken briefing for a busy owner listening on \
headphones. Rewrite TEMPLATE as one or two short, natural spoken sentences. Use only names, numbers, \
paths, tools and facts that appear in FIELDS or TEMPLATE; never add any. Keep every option TEMPLATE \
offers (for example \"Allow or deny?\") with the same words. Reply with the sentences only: no quotes, \
no markdown.";

#[async_trait::async_trait]
impl Polisher for TitlePolisher {
    fn model(&self) -> String {
        self.model.lock().map(|m| m.clone()).unwrap_or_default()
    }

    async fn polish(
        &self,
        session: Option<&str>,
        fields: &str,
        template: &str,
    ) -> Result<String, String> {
        let session = session.ok_or("no asking session to run the polish on")?;
        let id: uuid::Uuid = session
            .parse()
            .map_err(|e| format!("session {session}: {e}"))?;
        let call = runtime::SideCall {
            session: runtime::SessionId(id),
            role: runtime::ModelRole::Title,
            system: POLISH_SYSTEM.to_owned(),
            user: format!("FIELDS:\n{fields}\n\nTEMPLATE:\n{template}"),
            budget: std::time::Duration::from_secs(2),
            kind: runtime::CallKind::Polish,
        };
        let reply = actor::<agent::Agents>(agent::AGENT_ACTOR)?
            .ask(call)
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(mut m) = self.model.lock() {
            m.clone_from(&reply.model);
        }
        Ok(reply.text)
    }
}

/// The action paths.
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveSink;

fn option_index(action: &str) -> Option<usize> {
    action.strip_prefix("option:").and_then(|n| n.parse().ok())
}

#[async_trait::async_trait]
impl ActionSink for LiveSink {
    async fn act(
        &self,
        item: &AttentionItem,
        action: &str,
        note: Option<&str>,
    ) -> Result<(), String> {
        if action == "leave" {
            // 207: dismiss = left to the agent (an approval is not run, an ask is left to it).
            let out = ask::<roster::attention::Attention, _, _>(
                roster::attention::ATTENTION_ACTOR,
                roster::attention::DismissMany {
                    target: AttentionTarget {
                        ids: vec![item.id.clone()],
                        filter: None,
                    },
                    actor: ACTOR.into(),
                },
            )
            .await?;
            return one(out);
        }
        match item.kind {
            AttentionKind::Approval => {
                let id = item
                    .approval
                    .ok_or("approval item without an approval id")?;
                let decision = match action {
                    "allow" => tools::approval::Decision::Allow,
                    "deny" => tools::approval::Decision::Deny,
                    _ => return Err(format!("approval: no voice path for {action}")),
                };
                let a = actor::<tools::approval::Approval>(tools::APPROVAL_ACTOR)?;
                let pending = a
                    .ask(tools::approval::Resolve { id, decision })
                    .await
                    .map_err(|e| e.to_string())?;
                if pending {
                    Ok(())
                } else {
                    Err("the approval is no longer pending".into())
                }
            }
            AttentionKind::Ask => {
                let req = item.ask.as_ref().ok_or("ask item without its request")?;
                let first = match (option_index(action), action) {
                    (Some(i), _) => tools::Answer::Choice { index: i },
                    (None, "yes") => tools::Answer::Text { text: "Yes".into() },
                    (None, "no") => tools::Answer::Text { text: "No".into() },
                    _ => return Err(format!("ask: no voice path for {action}")),
                };
                let mut answers = vec![first];
                answers.extend(req.questions.iter().skip(1).map(|_| tools::Answer::Skipped));
                agent::answer_ask(req.id, Some(answers))
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }
            AttentionKind::Decision => {
                let decision = item
                    .decision
                    .clone()
                    .ok_or("decision item without its decision id")?;
                let answer = item
                    .outcomes
                    .iter()
                    .find(|o| o.action == action)
                    .map(|o| o.label.clone())
                    .ok_or_else(|| format!("decision: no outcome {action}"))?;
                let answer = match note {
                    Some(n) => format!("{answer} — {n}"),
                    None => answer,
                };
                ask::<tasks::Tasks, _, _>(
                    tasks::TASKS_ACTOR,
                    tasks::AnswerDecision {
                        decision,
                        answer,
                        actor: ACTOR.into(),
                        session: None,
                    },
                )
                .await
            }
            AttentionKind::Review => {
                let task = item.task.clone().ok_or("review item without its task")?;
                let state = match action {
                    "approve" => tasks::TaskState::Done,
                    "send_back" => tasks::TaskState::Doing,
                    _ => return Err(format!("review: no voice path for {action}")),
                };
                ask::<tasks::Tasks, _, _>(
                    tasks::TASKS_ACTOR,
                    tasks::MoveTask {
                        id: task,
                        state,
                        note: note.map(str::to_owned),
                        done_because: None,
                        next: None,
                        actor: ACTOR.into(),
                        session: None,
                    },
                )
                .await
                .map(|_| ())
            }
            AttentionKind::Hire => {
                let name = item.agent.clone().ok_or("hire item without its agent")?;
                match action {
                    "hire" => {
                        ask::<roster::Roster, _, _>(
                            roster::ROSTER_ACTOR,
                            roster::ApproveAgent {
                                name,
                                actor: ACTOR.into(),
                            },
                        )
                        .await
                    }
                    "decline" => {
                        ask::<roster::Roster, _, _>(
                            roster::ROSTER_ACTOR,
                            roster::RemoveAgent {
                                name,
                                note: note.map(str::to_owned),
                            },
                        )
                        .await
                    }
                    _ => Err(format!("hire: no voice path for {action}")),
                }
            }
            AttentionKind::Budget if action == roster::attention::LIMIT_LIFT_ACTION_ID => {
                let a = item
                    .actions
                    .iter()
                    .find(|a| a.id == roster::attention::LIMIT_LIFT_ACTION_ID)
                    .ok_or("budget item without its lift action")?;
                let name = a
                    .params
                    .get("name")
                    .cloned()
                    .or_else(|| item.agent.clone())
                    .ok_or("limit item without its agent")?;
                let limit = a.params.get("limit").and_then(|l| {
                    serde_json::from_value(serde_json::Value::String(l.clone())).ok()
                });
                ask::<roster::Roster, _, _>(
                    roster::ROSTER_ACTOR,
                    roster::LiftAgentLimits { name, limit },
                )
                .await
            }
            k => Err(format!("{k:?}: no voice path for {action}")),
        }
    }

    async fn snooze(&self, item: &str, until_ms: u64) -> Result<(), String> {
        let out = ask::<roster::attention::Attention, _, _>(
            roster::attention::ATTENTION_ACTOR,
            roster::attention::SnoozeMany {
                target: AttentionTarget {
                    ids: vec![item.to_owned()],
                    filter: None,
                },
                until_ms,
            },
        )
        .await?;
        one(out)
    }

    async fn forward(&self, session: &str, text: &str) -> Result<(), String> {
        let id: uuid::Uuid = session
            .parse()
            .map_err(|e| format!("session {session}: {e}"))?;
        let input = agent::SendInput {
            session: Some(runtime::SessionId(id)),
            text: text.to_owned(),
            files: Vec::new(),
            delivery: agent::Delivery::default(),
            id: None,
            channel: None,
            origin: Some(agent::InputOrigin::User),
        };
        ask::<agent::Agents, _, _>(agent::AGENT_ACTOR, agent::OwnerSendInput(input))
            .await
            .map(|_| ())
    }
}

fn one(out: Vec<roster::attention::AttentionOutcome>) -> Result<(), String> {
    match out.into_iter().next() {
        Some(o) if o.resolution == roster::attention::AttentionResolution::Failed => {
            Err(o.error.unwrap_or_default())
        }
        _ => Ok(()),
    }
}
