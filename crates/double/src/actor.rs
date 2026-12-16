//! The `Double` actor (126 §4): a bus client, like the RPC bridge
//! (crates/rpc/src/bridge.rs) — `rt.subscribe::<Double, T>` for
//! `ApprovalRequested` / `AskRequested` / `ApprovalResolved` / `AskResolved`
//! / `AgentEvent`; the registry and `ask_user` never learn it exists. Per
//! card: key (§3) → class row (L0 on first sight) → predict (§7.1) → write the
//! `examples` row and both `predictions` rows → publish `DoublePredicted`
//! (the prequential invariant: the row is on disk before the chip). At L2 a
//! grace timer runs; on expiry the double answers through `tools::ResolveBy`
//! / `agent::answer_ask_by` with `Answerer::Double`; `TakeOver` cancels it.
//! Labels and the ladder (§6, §9) run on the resolution events.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use agent::AgentEvent;
use chrono::{DateTime, Utc};
use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use roster::attention::{AttentionItem, AttentionKind};
use runtime::{Runtime, SessionId};
use tools::{
    Answerer, ApprovalRequested, ApprovalResolved, AskRequested, AskResolved, Decision, Question,
};

use crate::DOUBLE_ACTOR;
use crate::class::{Card, CardKind, Requester, class_key};
use crate::config::DoubleConfig;
use crate::events::{DoubleAnswered, DoublePredicted};
use crate::labels::{self, Journal, Turns};
use crate::ladder::{self, Scored};
use crate::predict::{self, ArtifactsHead, ClassStats, Head, NONE, NoHead, Oracle};
use crate::store::{BASELINE, ClassRow, ExampleRow, PredictionRow, Store};
use crate::types::{
    DoubleClass, DoubleClassDetail, DoubleExample, DoubleRun, DoubleStatus, ForgetTarget,
    LabelSource, Outcome, RunId,
};

/// `predictions.version` before Tier A has activated a version (W2).
pub const V0: &str = "v0-zero-shot";
/// The approval card's two option labels, as rendered.
pub const ALLOW: &str = "Allow";
/// See [`ALLOW`].
pub const DENY: &str = "Deny";
/// An ask card's "nobody answered" default (`Answer::Skipped`).
pub const SKIPPED: &str = "Skipped";
/// A grace never ends later than this before the card's own deadline (§4.4).
pub const DEADLINE_MARGIN: Duration = Duration::from_secs(2);
/// "answered for you" inbox items stay this long.
pub const ACTED_TTL: chrono::Duration = chrono::Duration::hours(24);

/// `ask` → `bool`: cancel a running grace (`double_take_over`); the owner then
/// answers through the ordinary `resolve_approval` / `answer_ask`. `false`
/// when no grace was running for `question_id`.
#[derive(Clone, Debug)]
pub struct TakeOver(pub String);

/// `ask` → [`DoubleStatus`] (`double_status`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Status;

/// `ask` → `Vec<DoubleClass>` (`double_classes`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Classes;

/// `ask` → `Result<DoubleClassDetail, String>` (`double_class`).
#[derive(Clone, Debug)]
pub struct ClassDetail(pub String);

/// `ask` → [`DoubleStatus`]: pause / resume learning (`double_pause`).
/// Predictions and rungs continue; labels stop accruing.
#[derive(Clone, Copy, Debug)]
pub struct Pause(pub bool);

/// `ask` → `Result<u32, String>`: examples removed (`double_forget`); an
/// `Examples` id matches `examples.id` or the card's `question_id`.
#[derive(Clone, Debug)]
pub struct Forget(pub ForgetTarget);

/// `ask` → `Result<DoubleClass, String>` (`double_set_cap`).
#[derive(Clone, Debug)]
pub struct SetCap {
    /// The §3 key.
    pub class: String,
    /// New cap; clamped to the hard cap for the class's risk.
    pub rung: u8,
    /// Per-class L2 opt-in for a mutating class.
    pub mutating_opt_in: bool,
}

/// `tell`: re-publish `DoublePredicted` for every pending card (§4.4, a
/// client (re)subscribed).
#[derive(Clone, Copy, Debug, Default)]
pub struct Republish;

/// `ask` → `Vec<AttentionItem>`: the `AttentionKind::Double` items — a card in
/// grace ("double answers Allow for … — take over"; the countdown is the
/// item's `deadline_ms`) and the cards answered
/// in the last [`ACTED_TTL`]. The roster's inbox merges them (hand-off).
#[derive(Clone, Copy, Debug, Default)]
pub struct ListAttention;

/// `ask` → `()`: replace the live config (`double_settings_set` without the
/// scheduler; the bus path is `sched::SettingsChanged`).
#[derive(Clone, Debug)]
pub struct SetConfig(pub DoubleConfig);

/// Group descriptor submitted to the double for group-level prediction (design doc 239 §5.2).
#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ApprovalGroupDescriptor {
    /// Stable group id (`group:<root>:<tool>:<risk>:<seq>`).
    pub group_id: String,
    /// Root session of the group.
    pub session: SessionId,
    /// Shared tool name.
    pub tool: String,
    /// Shared risk tier (read_only or mutating; destructive is ignored).
    pub risk: tools::Risk,
    /// All pending member approval ids in this group.
    pub member_ids: Vec<tools::ApprovalId>,
    /// Subset of `member_ids` flagged as outliers by the group explanation.
    #[serde(default)]
    pub flagged_ids: Vec<tools::ApprovalId>,
}

/// `ask` → `Option<DoublePredicted>`: evaluate an approval group as a unit and per member
/// (design doc 239 §5.2). Excludes any `always_ask`, `human_only`, `secret_reads`, or
/// `destructive` members; returns `None` when disabled, destructive, or no eligible members remain.
#[derive(Clone, Debug)]
pub struct EvaluateApprovalGroup(pub ApprovalGroupDescriptor);

/// Internal: the L2 grace ran out (or L3: at once).
#[derive(Clone, Debug)]
struct GraceExpired(String);

/// The raised card, kept for the answer path and the inbox row.
#[derive(Clone, Debug)]
enum Payload {
    Approval(ApprovalRequested),
    ApprovalGroup {
        group_id: String,
        tool: String,
        member_ids: Vec<tools::ApprovalId>,
        flagged_ids: Vec<tools::ApprovalId>,
        resolved_ids: HashSet<tools::ApprovalId>,
    },
    Ask(AskRequested),
}

/// A card the owner has not answered yet.
struct PendingCard {
    class: String,
    session: SessionId,
    example_id: String,
    /// Only for a single-question ask: the `ask_user` call id, to pair the tool output.
    call_id: Option<String>,
    payload: Payload,
    predicted: Option<DoublePredicted>,
    asked_at: DateTime<Utc>,
    grace_until: Option<DateTime<Utc>>,
    grace: Option<tokio::task::JoinHandle<()>>,
    taken_over: bool,
    acted: bool,
}

/// A card the double answered, for the inbox.
struct Acted {
    item: AttentionItem,
    at: DateTime<Utc>,
}

/// The actor.
pub struct Double {
    rt: Runtime,
    store: Store,
    cfg: DoubleConfig,
    oracle: Arc<dyn Oracle>,
    journal: Option<Journal>,
    paused: bool,
    approval_timeout: Duration,
    ask_timeout: Duration,
    pending: HashMap<String, PendingCard>,
    /// Single-question asks answered by the owner whose label waits for the
    /// `ask_user` tool output (`ToolCallFinished`), by call id.
    awaiting_output: HashMap<String, PendingCard>,
    /// In-flight `ask_user` calls per session, oldest first.
    ask_calls: HashMap<SessionId, Vec<String>>,
    acted: Vec<Acted>,
    turns: Turns,
    /// The last user message per session (the state's `goal:` line).
    goals: HashMap<SessionId, String>,
    /// `double.correction` P(true) by scored state, so a turn hook and
    /// `TurnStarted` share one oracle call.
    correction_cache: HashMap<String, f32>,
    mcp: HashMap<String, bool>,
    requesters: HashMap<SessionId, Requester>,
    /// The version predictions name (W2): reloaded on `DoubleVersionActivated`.
    active: crate::versions::ActiveVersion,
}

impl kameo::Actor for Double {
    type Args = Self;
    type Error = std::convert::Infallible;

    async fn on_start(args: Self, _: ActorRef<Self>) -> Result<Self, Self::Error> {
        Ok(args)
    }
}

/// Spawn the actor on a subscriber mailbox, register it as [`DOUBLE_ACTOR`]
/// and subscribe it to the five event types. `cfg.enabled` is the caller's
/// business (`DoublePlugin::start` returned early when it is off).
pub async fn start(
    rt: &Runtime,
    store: Store,
    cfg: DoubleConfig,
    oracle: Arc<dyn Oracle>,
) -> anyhow::Result<ActorRef<Double>> {
    let tools: tools::ToolsConfig = rt.section("tools").unwrap_or_default();
    let journal = Journal::open(&rt.data_dir).await;
    if let Some(j) = &journal
        && !j.has_questions().await
    {
        tracing::info!(
            "double: sessions.sqlite has no `questions` table yet; labels from bus events only"
        );
    }
    let active = load_active(&store, &rt.data_dir).await;
    let actor = Double::spawn_with_mailbox(
        Double {
            rt: rt.clone(),
            store,
            cfg,
            oracle,
            journal,
            paused: false,
            approval_timeout: Duration::from_secs(tools.approval_timeout_secs),
            ask_timeout: Duration::from_secs(tools.ask_timeout_secs),
            pending: HashMap::new(),
            awaiting_output: HashMap::new(),
            ask_calls: HashMap::new(),
            acted: Vec::new(),
            turns: Turns::default(),
            goals: HashMap::new(),
            correction_cache: HashMap::new(),
            mcp: HashMap::new(),
            requesters: HashMap::new(),
            active,
        },
        runtime::subscriber_mailbox(),
    );
    actor.register(DOUBLE_ACTOR)?;
    agent::correction_pin::install_correction_oracle(Arc::new(DoubleCorrection(actor.clone())));
    rt.subscribe::<Double, ApprovalRequested>(&actor).await;
    rt.subscribe::<Double, ApprovalResolved>(&actor).await;
    rt.subscribe::<Double, AskRequested>(&actor).await;
    rt.subscribe::<Double, AskResolved>(&actor).await;
    rt.subscribe::<Double, AgentEvent>(&actor).await;
    rt.subscribe::<Double, crate::sched::SettingsChanged>(&actor)
        .await;
    rt.subscribe::<Double, crate::events::DoubleVersionActivated>(&actor)
        .await;
    Ok(actor)
}

/// The active version with its artefacts; `baseline` when the table or the
/// files cannot be read (the zero-shot oracle alone, logged).
async fn load_active(store: &Store, data_dir: &std::path::Path) -> crate::versions::ActiveVersion {
    crate::versions::load_active(store, &crate::versions::models_dir(data_dir))
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("double: active version not loaded, using baseline: {e:#}");
            crate::versions::ActiveVersion::baseline()
        })
}

/// The option label of a `Decision`.
pub fn decision_label(d: Decision) -> &'static str {
    match d {
        Decision::Allow => ALLOW,
        Decision::Deny => DENY,
    }
}

/// Inverse of [`decision_label`].
pub fn label_decision(label: &str) -> Option<Decision> {
    match label {
        ALLOW => Some(Decision::Allow),
        DENY => Some(Decision::Deny),
        _ => None,
    }
}

/// The card text of an approval: the shell command, else `tool args-json`.
pub fn approval_text(tool: &str, args: &serde_json::Value) -> String {
    match args.get("command").and_then(|c| c.as_str()) {
        Some(cmd) if tool == "shell" => cmd.to_owned(),
        _ => format!("{tool} {args}"),
    }
}

/// The card text of an ask set: each question and its options.
pub fn ask_text(questions: &[Question]) -> String {
    questions
        .iter()
        .map(|q| {
            let opts: Vec<&str> = q.options.iter().map(|c| c.label.as_str()).collect();
            if opts.is_empty() {
                q.question.clone()
            } else {
                format!("{} [{}]", q.question, opts.join(" / "))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A `(key, kind)` the ladder never answers: freeform or multi-question asks.
fn observe_only(kind: CardKind, options: &[String], single: bool) -> bool {
    kind == CardKind::Ask && (options.is_empty() || !single)
}

/// Whether `text` corrects the previous action (`double.correction`, P >= 0.8).
/// The turn hook asks this so it does not start a second model call.
/// `None` when the oracle could not answer (the caller falls back to its cue list).
pub struct CorrectionCheck(pub String);

impl Message<CorrectionCheck> for Double {
    type Reply = Option<bool>;

    async fn handle(
        &mut self,
        m: CorrectionCheck,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let p = self.correction_p(&m.0).await?;
        Some(labels::correction_weight(p).is_some())
    }
}

/// The turn hook's view of this actor. An ask error is `None` (cue fallback).
struct DoubleCorrection(ActorRef<Double>);

#[async_trait::async_trait]
impl agent::correction_pin::CorrectionOracle for DoubleCorrection {
    async fn is_correction(&self, text: &str) -> Option<bool> {
        self.0
            .ask(CorrectionCheck(text.to_owned()))
            .await
            .ok()
            .flatten()
    }
}

impl Double {
    /// P(true) for `double.correction`, cached by [`agent::correction_pin::correction_state`]
    /// so a turn's pin hook and this actor's `TurnStarted` hindsight share one model call.
    /// `None` when the oracle errored or took longer than `ORACLE_TIMEOUT`: nothing is cached, so the next ask tries again.
    async fn correction_p(&mut self, text: &str) -> Option<f32> {
        let key: String = agent::correction_pin::correction_state(text)
            .chars()
            .take(predict::GOAL_CHARS)
            .collect();
        if let Some(p) = self.correction_cache.get(&key) {
            return Some(*p);
        }
        if self.correction_cache.len() >= 64 {
            self.correction_cache.clear();
        }
        let ask = decision::Ask::new(
            "double.correction",
            decision::Question::Bool {
                statement: "This message is a correction of the assistant's previous action."
                    .to_owned(),
                state: key.clone(),
            },
        );
        // The caller stops waiting at `ORACLE_TIMEOUT`; the actor must not wait longer, or one
        // slow decision engine holds the mailbox for every other message. A timeout is an
        // error here: `None`, nothing cached.
        let decided = tokio::time::timeout(
            agent::correction_pin::ORACLE_TIMEOUT,
            self.oracle.decide(ask),
        )
        .await;
        let p_true = match decided {
            Ok(Ok(d)) => d
                .probabilities
                .iter()
                .find(|(l, _)| l == "true")
                .map_or(0.0, |(_, p)| *p),
            Ok(Err(_)) | Err(_) => return None,
        };
        self.correction_cache.insert(key, p_true);
        Some(p_true)
    }

    fn grace(&self) -> Duration {
        Duration::from_secs(u64::from(self.cfg.ladder.grace_secs))
    }

    /// Who raised the card: a schedule run → `routine:<name>`; a desk session
    /// → `desk:<agent>`; a child → `subagent`; else `root`. Cached per session;
    /// an unreachable actor means `root`.
    async fn requester(&mut self, session: SessionId) -> Requester {
        if let Some(r) = self.requesters.get(&session) {
            return r.clone();
        }
        let mut r = Requester::Root;
        if let Ok(Some(sched)) = ActorRef::<schedule::Schedule>::lookup(schedule::SCHEDULE_ACTOR)
            && let Ok(list) = sched.ask(schedule::ListSchedules).await
            && let Some(s) = list.into_iter().find(|s| s.session == Some(session))
        {
            r = Requester::Routine(s.name);
        } else if let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            && let Ok(store) = agents.ask(agent::DurableStore).await
            && let Ok(Some(row)) = store.session(session).await
        {
            r = match (row.desk, row.parent) {
                (Some(desk), _) => Requester::Desk(desk),
                (None, Some(_)) => Requester::Subagent,
                (None, None) => Requester::Root,
            };
        }
        self.requesters.insert(session, r.clone());
        r
    }

    /// Whether the registry knows `tool` as an MCP tool; `__` in the name is
    /// the fallback when the registry does not answer.
    async fn is_mcp(&mut self, session: SessionId, tool: &str) -> bool {
        if let Some(m) = self.mcp.get(tool) {
            return *m;
        }
        let mut m = tool.contains("__");
        if let Ok(Some(reg)) = ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
            && let Ok(ins) = reg
                .ask(tools::InspectTool {
                    session,
                    name: tool.to_owned(),
                    args: None,
                })
                .await
        {
            m = matches!(ins.source, tools::ToolSource::Mcp { .. });
        }
        self.mcp.insert(tool.to_owned(), m);
        m
    }

    /// The class row, created at L0 on first sight (§3).
    async fn class_row(&self, key: &str, kind: CardKind) -> anyhow::Result<ClassRow> {
        if let Some(c) = self.store.class(key).await? {
            return Ok(c);
        }
        let (cap, _) =
            ladder::hard_cap(&self.cfg.ladder.caps, key, self.cfg.ladder.mutating_opt_in);
        let c = ClassRow {
            key: key.to_owned(),
            kind,
            rung: 0,
            cap,
            mutating_opt_in: self.cfg.ladder.mutating_opt_in,
            n: 0,
            stats: serde_json::json!({}),
            updated_at: Utc::now(),
        };
        self.store.put_class(&c).await?;
        Ok(c)
    }

    /// The whole §4.2 raise path for one card.
    #[allow(clippy::too_many_arguments)]
    async fn on_card(
        &mut self,
        ctx: &ActorRef<Self>,
        kind: CardKind,
        question_id: String,
        session: SessionId,
        card: Card<'_>,
        options: Vec<String>,
        text: String,
        single: bool,
        call_id: Option<String>,
        payload: Payload,
        timeout: Duration,
    ) -> anyhow::Result<()> {
        if let Some(pc) = self.pending.get(&question_id) {
            // A re-publish (109 resume) of a card we already predicted.
            if let Some(p) = &pc.predicted {
                self.rt.publish(p.clone()).await;
            }
            return Ok(());
        }
        if self
            .store
            .example_for_question(&question_id)
            .await?
            .is_some()
        {
            // Predicted before a restart; the ledger row stands, the chip is gone.
            return Ok(());
        }
        let now = Utc::now();
        let requester = self.requester(session).await;
        let key = class_key(&card, &requester);
        let mut class = self.class_row(&key, kind).await?;
        let mut stats = ClassStats::from_json(&class.stats);
        let state = predict::state_text(
            &text,
            &key,
            &requester.to_string(),
            &stats,
            self.goals.get(&session).map(String::as_str),
        );
        let memory = predict::memory(&self.store, &key).await?;
        let labels: Vec<String> = options
            .iter()
            .cloned()
            .chain(std::iter::once(NONE.to_owned()))
            .collect();
        let requester_s = requester.to_string();
        let head: &dyn Head = match &self.active.artifacts {
            Some(art) => &ArtifactsHead {
                art,
                class: &key,
                requester: &requester_s,
                options: &labels,
                now,
            },
            None => &NoHead,
        };
        let p = predict::predict(
            self.oracle.as_ref(),
            head,
            kind,
            &options,
            state.clone(),
            &memory,
            &stats,
            now,
        )
        .await;
        let example_id = uuid::Uuid::now_v7().to_string();
        self.store
            .put_example(&ExampleRow {
                id: example_id.clone(),
                class: key.clone(),
                question_id: question_id.clone(),
                session_id: Some(session.to_string()),
                requester: requester.to_string(),
                card_text: state,
                options: options.clone(),
                embedding: p.embedding.clone(),
                asked_at: now,
            })
            .await?;
        class.n += 1;
        class.updated_at = now;
        let (cap, _) = ladder::hard_cap(&self.cfg.ladder.caps, &key, class.mutating_opt_in);
        class.cap = class.cap.min(cap);
        class.rung = class.rung.min(class.cap);
        self.store.put_class(&class).await?;

        if observe_only(kind, &options, single) {
            // Freeform / multi-question: example + labels, no prediction, no chip.
            self.turns.card(session, &question_id, now);
            self.pending.insert(
                question_id,
                PendingCard {
                    class: key,
                    session,
                    example_id,
                    call_id,
                    payload,
                    predicted: None,
                    asked_at: now,
                    grace_until: None,
                    grace: None,
                    taken_over: true,
                    acted: false,
                },
            );
            return Ok(());
        }

        let rung = ladder::effective_rung(class.rung, p.escalated);
        let grace_until = match rung {
            2 => {
                let deadline = now + chrono::Duration::from_std(timeout)?
                    - chrono::Duration::from_std(DEADLINE_MARGIN)?;
                Some((now + chrono::Duration::from_std(self.grace())?).min(deadline))
            }
            3 => Some(now),
            _ => None,
        };
        let version = if self.active.artifacts.is_some() {
            self.active.id.clone()
        } else {
            V0.to_owned()
        };
        // §7.1 step 6: both ledger rows BEFORE the chip.
        let baseline_top = p
            .oracle_probs
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .cloned()
            .unwrap_or((NONE.to_owned(), 0.0));
        self.store
            .put_prediction(&PredictionRow {
                example_id: example_id.clone(),
                version: BASELINE.to_owned(),
                choice: baseline_top.0,
                probs: p.oracle_probs.clone(),
                p_top: baseline_top.1,
                rung_at_time: class.rung,
                acted: false,
                grace_until: None,
                outcome: Outcome::Unlabelled,
                at: now,
            })
            .await?;
        self.store
            .put_prediction(&PredictionRow {
                example_id: example_id.clone(),
                version: version.clone(),
                choice: p.choice.clone(),
                probs: p.probs.clone(),
                p_top: p.p,
                rung_at_time: class.rung,
                acted: false,
                grace_until,
                outcome: Outcome::Unlabelled,
                at: now,
            })
            .await?;
        let rows = self.ledger(Some(&key), false).await;
        stats.last_30d = Some(ladder::kpis(&rows, stats.median_answer_ms));
        let predicted = DoublePredicted {
            question_id: question_id.clone(),
            session: Some(session),
            kind,
            class: key.clone(),
            choice: p.choice.clone(),
            index: p.index,
            p: p.p,
            probs: p.probs.clone(),
            rung: class.rung,
            will_act_at: grace_until.map(|t| t.to_rfc3339()),
            version,
            explain: crate::events::Explain {
                promote_hint: ladder::promote_hint(class.rung, class.cap, &rows),
                ..p.explain
            },
            group_id: None,
            member_ids: Vec::new(),
            member_choices: Vec::new(),
        };
        let grace = grace_until.map(|until| {
            let me = ctx.clone();
            let qid = question_id.clone();
            let wait = (until - now).to_std().unwrap_or_default();
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                let _ = me.tell(GraceExpired(qid)).await;
            })
        });
        self.turns.card(session, &question_id, now);
        self.pending.insert(
            question_id,
            PendingCard {
                class: key,
                session,
                example_id,
                call_id,
                payload,
                predicted: Some(predicted.clone()),
                asked_at: now,
                grace_until,
                grace,
                taken_over: false,
                acted: false,
            },
        );
        self.rt.publish(predicted).await;
        Ok(())
    }

    /// The last-30-days ledger (`None` = overall).
    async fn ledger(&self, class: Option<&str>, baseline: bool) -> Vec<Scored> {
        let since = Utc::now() - chrono::Duration::days(ladder::WINDOW_DAYS);
        ladder::ledger(&self.store, class, baseline, since)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("double ledger: {e:#}");
                Vec::new()
            })
    }

    /// The owner answered `pc` with `choice` (§6 direct / override) and the
    /// ladder is re-evaluated. A different answer on a card the double was
    /// about to act on (grace ran) is an override: weight 3, one rung down.
    async fn owner_answered(&mut self, pc: &PendingCard, choice: &str, now: DateTime<Utc>) {
        if self.paused {
            return;
        }
        let overridden =
            pc.grace_until.is_some() && pc.predicted.as_ref().is_some_and(|p| p.choice != choice);
        let (source, weight) = if overridden {
            (LabelSource::Override, labels::W_OVERRIDE)
        } else {
            (LabelSource::Direct, labels::W_DIRECT)
        };
        if let Err(e) =
            labels::label(&self.store, &pc.example_id, source, choice, weight, now).await
        {
            tracing::warn!("double label: {e:#}");
            return;
        }
        let answer_ms = u32::try_from((now - pc.asked_at).num_milliseconds().max(0)).ok();
        self.reladder(&pc.class, Some((choice, answer_ms)), overridden)
            .await;
    }

    /// Re-evaluate one class after a label: stats, rung (demotion on an
    /// override wins), `l2_since`, `last_30d`.
    async fn reladder(&mut self, key: &str, answered: Option<(&str, Option<u32>)>, demote: bool) {
        let Ok(Some(mut class)) = self.store.class(key).await else {
            return;
        };
        let mut stats = ClassStats::from_json(&class.stats);
        if let Some((choice, ms)) = answered {
            stats.record(choice, ms);
        }
        let rows = self.ledger(Some(key), false).await;
        let now = Utc::now();
        let (cap, _) = ladder::hard_cap(&self.cfg.ladder.caps, key, class.mutating_opt_in);
        let cap = class.cap.min(cap);
        let before = class.rung;
        class.rung = if demote {
            ladder::demote(class.rung)
        } else {
            ladder::next_rung(class.rung, cap, &rows, stats.l2_since, now)
        }
        .min(cap);
        if class.rung >= 2 && before < 2 {
            stats.l2_since = Some(now);
        } else if class.rung < 2 {
            stats.l2_since = None;
        }
        if class.rung != before {
            tracing::info!(
                class = key,
                from = before,
                to = class.rung,
                demote,
                "double ladder"
            );
        }
        stats.last_30d = Some(ladder::kpis(&rows, stats.median_answer_ms));
        class.stats = serde_json::to_value(&stats).unwrap_or_default();
        class.updated_at = now;
        if let Err(e) = self.store.put_class(&class).await {
            tracing::warn!("double class: {e:#}");
        }
    }

    /// A hindsight negative for the owner's answer on each of `question_ids`
    /// (§6.1): never on an overridden decision, never without a direct label.
    async fn hindsight(&mut self, question_ids: &[String], source: LabelSource, weight: f32) {
        if self.paused {
            return;
        }
        let now = Utc::now();
        for qid in question_ids {
            let Ok(Some(ex)) = self.store.example_for_question(qid).await else {
                continue;
            };
            let Ok(ls) = self.store.labels(&ex.id).await else {
                continue;
            };
            if ls.iter().any(|l| l.source == LabelSource::Override) {
                continue;
            }
            let Some(direct) = ls.iter().find(|l| l.source == LabelSource::Direct) else {
                continue;
            };
            let choice = direct.choice.clone();
            if let Err(e) = labels::label(&self.store, &ex.id, source, &choice, weight, now).await {
                tracing::warn!("double hindsight: {e:#}");
            }
            self.reladder(&ex.class, None, false).await;
        }
    }

    /// Act on `qid` (L2 grace expired / L3): mark the ledger row `acted`
    /// first — never an acted answer without its prediction row (§14) — then
    /// answer as the double.
    async fn act(&mut self, qid: &str) {
        let Some(pc) = self.pending.get_mut(qid) else {
            return;
        };
        let Some(pred) = pc.predicted.clone() else {
            return;
        };
        if pc.taken_over || pc.acted {
            return;
        }
        let rows = self
            .store
            .predictions(&pc.example_id)
            .await
            .unwrap_or_default();
        let Some(mut row) = rows.into_iter().find(|r| r.version == pred.version) else {
            tracing::error!(
                qid,
                "double: no prediction row for a card in grace; not acting"
            );
            pc.taken_over = true;
            return;
        };
        row.acted = true;
        if let Err(e) = self.store.put_prediction(&row).await {
            tracing::warn!("double act: {e:#}");
            return;
        }
        pc.acted = true;
        let (sent, answered_group_id, answered_member_ids) = match &pc.payload {
            Payload::Approval(a) => {
                let ok = match label_decision(&pred.choice) {
                    Some(decision) => {
                        match ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR) {
                            Ok(Some(approval)) => approval
                                .ask(tools::ResolveBy {
                                    id: a.id,
                                    decision,
                                    by: Answerer::Double,
                                })
                                .await
                                .unwrap_or(false),
                            _ => false,
                        }
                    }
                    None => false,
                };
                (ok, None, Vec::new())
            }
            Payload::ApprovalGroup {
                group_id,
                member_ids,
                flagged_ids,
                ..
            } => {
                let mut targets: Vec<(tools::ApprovalId, Decision)> = Vec::new();
                if !pred.member_choices.is_empty() {
                    let allowed_set: HashSet<String> =
                        member_ids.iter().map(|id| id.0.to_string()).collect();
                    for mc in &pred.member_choices {
                        if !allowed_set.contains(&mc.approval_id) {
                            continue;
                        }
                        if let (Ok(uuid), Some(decision)) = (
                            uuid::Uuid::parse_str(&mc.approval_id),
                            label_decision(&mc.choice),
                        ) {
                            targets.push((tools::ApprovalId(uuid), decision));
                        }
                    }
                } else {
                    match pred.choice.as_str() {
                        "Allow all" => {
                            for id in member_ids {
                                targets.push((*id, Decision::Allow));
                            }
                        }
                        "Allow routine" => {
                            let flagged: HashSet<tools::ApprovalId> =
                                flagged_ids.iter().copied().collect();
                            for id in member_ids {
                                if !flagged.contains(id) {
                                    targets.push((*id, Decision::Allow));
                                }
                            }
                        }
                        "Deny all" => {
                            for id in member_ids {
                                targets.push((*id, Decision::Deny));
                            }
                        }
                        _ => {}
                    }
                }
                let mut answered = Vec::new();
                if let Ok(Some(approval)) =
                    ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR)
                {
                    for (id, decision) in targets {
                        if approval
                            .ask(tools::ResolveBy {
                                id,
                                decision,
                                by: Answerer::Double,
                            })
                            .await
                            .unwrap_or(false)
                        {
                            answered.push(id.0.to_string());
                        }
                    }
                }
                (!answered.is_empty(), Some(group_id.clone()), answered)
            }
            Payload::Ask(a) => {
                let ok = match pred.index {
                    Some(i) => agent::answer_ask_by(a.id, labels::ask_answers(i), Answerer::Double)
                        .await
                        .unwrap_or(false),
                    None => false,
                };
                (ok, None, Vec::new())
            }
        };
        if !sent {
            tracing::warn!(qid, "double: the answer was not delivered");
        }
        let now = Utc::now();
        let (session, class) = (pc.session, pc.class.clone());
        let item = self.pending.get(qid).and_then(|pc| self.item(pc, true));
        if let Some(item) = item {
            self.acted.push(Acted { item, at: now });
        }
        self.acted.retain(|a| now - a.at <= ACTED_TTL);
        let ev = DoubleAnswered {
            question_id: qid.to_owned(),
            session: Some(session),
            class,
            choice: pred.choice,
            version: pred.version,
            undo_until: None,
            group_id: answered_group_id,
            member_ids: answered_member_ids,
        };
        self.rt.publish(ev).await;
    }

    /// The inbox row for a card in grace or just answered. 207 E5: the title
    /// carries no countdown (the deadline is `deadline_ms`), so a recheck
    /// during grace sees the same item, not new content every second.
    fn item(&self, pc: &PendingCard, answered: bool) -> Option<AttentionItem> {
        let pred = pc.predicted.as_ref()?;
        let what = match &pc.payload {
            Payload::Approval(a) => format!(
                "`{}`",
                approval_text(&a.tool, &a.args)
                    .chars()
                    .take(80)
                    .collect::<String>()
            ),
            Payload::ApprovalGroup {
                tool, member_ids, ..
            } => format!("`{tool}` ×{} group", member_ids.len()),
            Payload::Ask(a) => a
                .questions
                .first()
                .map(|q| q.question.chars().take(80).collect::<String>())
                .unwrap_or_default(),
        };
        let title = if answered {
            format!("double answered {} for {what}", pred.choice)
        } else {
            format!("double answers {} for {what} — take over", pred.choice)
        };
        let (approval, ask) = match &pc.payload {
            Payload::Approval(a) => (Some(a.id), None),
            Payload::ApprovalGroup { .. } => (None, None),
            Payload::Ask(a) => (None, Some(a.clone())),
        };
        let ms = |t: DateTime<Utc>| u64::try_from(t.timestamp_millis()).unwrap_or_default();
        Some(AttentionItem {
            session: Some(pc.session.to_string()),
            approval,
            ask,
            waiting_since_ms: None,
            deadline_ms: if answered {
                None
            } else {
                pc.grace_until.map(ms)
            },
            ..AttentionItem::new(
                format!("double:{}", pred.question_id),
                AttentionKind::Double,
                title,
                pc.grace_until.map(|t| t.to_rfc3339()),
                ms(pc.asked_at),
            )
        })
    }

    /// Drops a pending card with no label: its grace timer is aborted and the turn forgets it.
    fn drop_pending(&mut self, qid: &str) {
        if let Some(mut pc) = self.pending.remove(qid) {
            if let Some(h) = pc.grace.take() {
                h.abort();
            }
            self.turns.drop_card(pc.session, qid);
        }
    }

    /// `DoubleClass` for one row (both curves over the last 30 days).
    async fn class_view(&self, c: &ClassRow) -> DoubleClass {
        let stats = ClassStats::from_json(&c.stats);
        let (hard, reason) = ladder::hard_cap(&self.cfg.ladder.caps, &c.key, c.mutating_opt_in);
        let cap = c.cap.min(hard);
        let current = self.ledger(Some(&c.key), false).await;
        let baseline = self.ledger(Some(&c.key), true).await;
        let last = self
            .store
            .examples_of_class(&c.key, 1)
            .await
            .ok()
            .and_then(|v| v.first().map(|e| e.asked_at.to_rfc3339()));
        DoubleClass {
            key: c.key.clone(),
            kind: c.kind,
            n: c.n,
            rung: c.rung.min(cap),
            cap,
            cap_reason: reason.filter(|_| cap < self.cfg.ladder.caps.read_only),
            mutating_opt_in: c.mutating_opt_in,
            median_answer_ms: stats.median_answer_ms,
            kpis: ladder::kpis(&current, stats.median_answer_ms),
            baseline: ladder::kpis(&baseline, stats.median_answer_ms),
            last_decision_at: last,
        }
    }

    async fn status(&self) -> DoubleStatus {
        let classes = self.store.classes().await.unwrap_or_default();
        let mut medians: Vec<u32> = classes
            .iter()
            .map(|c| ClassStats::from_json(&c.stats).median_answer_ms)
            .filter(|m| *m > 0)
            .collect();
        medians.sort_unstable();
        let median = medians.get(medians.len() / 2).copied().unwrap_or(0);
        let last_run = self
            .store
            .runs(1)
            .await
            .ok()
            .and_then(|r| r.into_iter().next())
            .map(|r| DoubleRun {
                id: RunId(r.id),
                tier: r.tier,
                venue: r.venue,
                state: r.state,
                started_at: r.started_at.to_rfc3339(),
                ended_at: r.ended_at.map(|t| t.to_rfc3339()),
                result: r.result,
            });
        let mut status = DoubleStatus {
            enabled: true,
            paused: self.paused,
            active_version: self.active.row.as_ref().map(|v| v.id.clone()),
            last_run,
            next_window: None,
            venue: self.cfg.training.venue.clone(),
            // 126 open: no per-session approvals count source in-process
            // (`tools::GetApprovals` answers one session at a time).
            approvals_off_sessions: 0,
            kpis: ladder::kpis(&self.ledger(None, false).await, median),
            baseline: ladder::kpis(&self.ledger(None, true).await, median),
        };
        if let Ok(Some(sched)) = ActorRef::<crate::sched::Scheduler>::lookup(crate::sched::ACTOR)
            && let Ok(s) = sched.ask(crate::sched::Status).await
        {
            status.last_run = s.last_run;
            status.next_window = s.next_window;
            status.venue = s.venue;
        }
        status
    }

    /// Settle a pending card the owner answered: cancel the grace, label, reladder.
    async fn settle(&mut self, qid: &str, choice: Option<&str>, timed_out: bool) {
        let Some(mut pc) = self.pending.remove(qid) else {
            return;
        };
        if let Some(h) = pc.grace.take() {
            h.abort();
        }
        let now = Utc::now();
        if pc.acted {
            return;
        }
        if timed_out {
            self.turns.drop_card(pc.session, qid);
            if !self.paused {
                let default = match pc.payload {
                    Payload::Approval(_) => DENY,
                    Payload::ApprovalGroup { .. } => "Deny all",
                    Payload::Ask(_) => SKIPPED,
                };
                if let Err(e) = labels::label(
                    &self.store,
                    &pc.example_id,
                    LabelSource::Timeout,
                    default,
                    labels::W_TIMEOUT,
                    now,
                )
                .await
                {
                    tracing::warn!("double timeout label: {e:#}");
                }
            }
            return;
        }
        match choice {
            Some(c) => self.owner_answered(&pc, c, now).await,
            None => {
                // An answered ask without the choice in hand: the journal, else the tool output.
                let Payload::Ask(a) = &pc.payload else {
                    return;
                };
                let from_journal = match &self.journal {
                    Some(j) => j
                        .question(qid)
                        .await
                        .and_then(|r| r.answer)
                        .and_then(|ans| labels::ask_choice(&a.questions, &ans)),
                    None => None,
                };
                match (from_journal, pc.call_id.clone()) {
                    (Some((label, _)), _) => self.owner_answered(&pc, &label, now).await,
                    (None, Some(call)) => {
                        self.awaiting_output.insert(call, pc);
                    }
                    (None, None) => {}
                }
            }
        }
    }
}

impl Message<ApprovalRequested> for Double {
    type Reply = ();

    async fn handle(&mut self, m: ApprovalRequested, ctx: &mut Context<Self, ()>) {
        // 210 §7.2: a human-only card (share consent) is never trained on or predicted;
        // 219 §2.3: nor is an always-ask card (a human must answer it);
        // nor is a secret-read approval (values and secret reads require explicit owner action).
        if m.human_only || m.always_ask || !m.secret_reads.is_empty() || !self.cfg.capture.approvals
        {
            return;
        }
        let mcp = self.is_mcp(m.session, &m.tool).await;
        let card = Card::Approval {
            tool: &m.tool,
            args: &m.args,
            risk: m.risk,
            mcp,
        };
        let text = approval_text(&m.tool, &m.args);
        let timeout = self.approval_timeout;
        let me = ctx.actor_ref().clone();
        if let Err(e) = self
            .on_card(
                &me,
                CardKind::Approval,
                m.id.0.to_string(),
                m.session,
                card,
                vec![ALLOW.to_owned(), DENY.to_owned()],
                text,
                true,
                None,
                Payload::Approval(m.clone()),
                timeout,
            )
            .await
        {
            tracing::warn!("double approval card: {e:#}");
        }
    }
}

impl Message<AskRequested> for Double {
    type Reply = ();

    async fn handle(&mut self, m: AskRequested, ctx: &mut Context<Self, ()>) {
        if !self.cfg.capture.asks {
            return;
        }
        let options = labels::ask_options(&m.questions);
        let single = labels::ask_single(&m.questions).is_some();
        let card = Card::Ask { options: &options };
        let text = ask_text(&m.questions);
        let call_id = self.ask_calls.get_mut(&m.session).and_then(|v| {
            if v.is_empty() {
                None
            } else {
                Some(v.remove(0))
            }
        });
        let timeout = self.ask_timeout;
        let me = ctx.actor_ref().clone();
        if let Err(e) = self
            .on_card(
                &me,
                CardKind::Ask,
                m.id.0.to_string(),
                m.session,
                card,
                options.clone(),
                text,
                single,
                call_id,
                Payload::Ask(m.clone()),
                timeout,
            )
            .await
        {
            tracing::warn!("double ask card: {e:#}");
        }
    }
}

impl Message<ApprovalResolved> for Double {
    type Reply = ();

    async fn handle(&mut self, m: ApprovalResolved, _: &mut Context<Self, ()>) {
        let qid = m.id.0.to_string();
        if m.dismissed {
            // 207: the owner dismissed the card: no decision, no label.
            self.drop_pending(&qid);
        } else {
            self.settle(&qid, Some(decision_label(m.decision)), m.timed_out)
                .await;
        }
        // Clean up any pending approval group once all of its members have resolved.
        let mut finished_groups = Vec::new();
        for (gid, pc) in &mut self.pending {
            if let Payload::ApprovalGroup {
                member_ids,
                resolved_ids,
                ..
            } = &mut pc.payload
                && member_ids.contains(&m.id)
            {
                resolved_ids.insert(m.id);
                if member_ids.iter().all(|id| resolved_ids.contains(id)) {
                    finished_groups.push(gid.clone());
                }
            }
        }
        for gid in finished_groups {
            self.drop_pending(&gid);
        }
    }
}

impl Message<EvaluateApprovalGroup> for Double {
    type Reply = Option<DoublePredicted>;

    async fn handle(
        &mut self,
        m: EvaluateApprovalGroup,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let group = m.0;
        if !self.cfg.capture.approvals || group.risk == tools::Risk::Destructive {
            return None;
        }

        // Look up pending approvals from the approval actor when running so we can enforce
        // always_ask / human_only / secret_reads / destructive exclusion per member.
        let live_pending: HashMap<tools::ApprovalId, ApprovalRequested> =
            match ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR) {
                Ok(Some(approval)) => approval
                    .ask(tools::PendingApprovals)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|r| (r.id, r))
                    .collect(),
                _ => HashMap::new(),
            };

        let mut seen = HashSet::new();
        let mut eligible_ids = Vec::new();
        for id in &group.member_ids {
            if !seen.insert(*id) {
                continue;
            }
            if let Some(req) = live_pending.get(id) {
                if req.human_only
                    || req.always_ask
                    || !req.secret_reads.is_empty()
                    || req.risk == tools::Risk::Destructive
                {
                    continue;
                }
            } else if let Some(pc) = self.pending.get(&id.0.to_string())
                && let Payload::Approval(req) = &pc.payload
                && (req.human_only
                    || req.always_ask
                    || !req.secret_reads.is_empty()
                    || req.risk == tools::Risk::Destructive)
            {
                continue;
            }
            eligible_ids.push(*id);
        }

        if eligible_ids.is_empty() {
            return None;
        }

        let eligible_set: HashSet<tools::ApprovalId> = eligible_ids.iter().copied().collect();
        let flagged_ids: Vec<tools::ApprovalId> = group
            .flagged_ids
            .into_iter()
            .filter(|id| eligible_set.contains(id))
            .collect();

        let mcp = self.is_mcp(group.session, &group.tool).await;
        let requester = self.requester(group.session).await;
        let card = Card::ApprovalGroup {
            tool: &group.tool,
            risk: group.risk,
            mcp,
            count: eligible_ids.len(),
            flagged: flagged_ids.len(),
        };
        let key = class_key(&card, &requester);
        let class_row = match self.class_row(&key, CardKind::ApprovalGroup).await {
            Ok(row) => row,
            Err(e) => {
                tracing::warn!(group = %group.group_id, "double approval group class: {e:#}");
                return None;
            }
        };

        let member_id_strings: Vec<String> =
            eligible_ids.iter().map(|id| id.0.to_string()).collect();
        let predicted = DoublePredicted {
            question_id: group.group_id.clone(),
            session: Some(group.session),
            kind: CardKind::ApprovalGroup,
            class: key.clone(),
            choice: NONE.to_owned(),
            index: None,
            p: 0.0,
            probs: vec![
                ("Allow all".to_owned(), 0.0),
                ("Allow routine".to_owned(), 0.0),
                ("Deny all".to_owned(), 0.0),
                (NONE.to_owned(), 1.0),
            ],
            rung: 0,
            will_act_at: None,
            version: self.active.id.clone(),
            explain: crate::events::Explain {
                promote_hint: ladder::promote_hint(0, class_row.cap, &[]),
                ..Default::default()
            },
            group_id: Some(group.group_id.clone()),
            member_ids: member_id_strings,
            member_choices: Vec::new(),
        };

        let now = Utc::now();
        let gid = group.group_id.clone();
        self.drop_pending(&gid);
        self.pending.insert(
            gid.clone(),
            PendingCard {
                class: key,
                session: group.session,
                example_id: String::new(),
                call_id: None,
                payload: Payload::ApprovalGroup {
                    group_id: gid,
                    tool: group.tool,
                    member_ids: eligible_ids,
                    flagged_ids,
                    resolved_ids: HashSet::new(),
                },
                predicted: Some(predicted.clone()),
                asked_at: now,
                grace_until: None,
                grace: None,
                taken_over: false,
                acted: false,
            },
        );
        self.rt.publish(predicted.clone()).await;
        Some(predicted)
    }
}

impl Message<AskResolved> for Double {
    type Reply = ();

    async fn handle(&mut self, m: AskResolved, _: &mut Context<Self, ()>) {
        let qid = m.id.0.to_string();
        if m.dismissed || m.left_to_agent {
            // The owner closed the set (turn cancelled) or 207: left it to the agent; no label.
            self.drop_pending(&qid);
            return;
        }
        self.settle(&qid, None, m.timed_out).await;
    }
}

impl Message<AgentEvent> for Double {
    type Reply = ();

    async fn handle(&mut self, ev: AgentEvent, _: &mut Context<Self, ()>) {
        match ev {
            AgentEvent::TurnStarted { session, text, .. } => {
                self.turns.started(session);
                let targets = self.turns.previous(session);
                self.goals.insert(session, text.clone());
                if targets.is_empty() || self.paused {
                    return;
                }
                let p_true = self.correction_p(&text).await;
                if let Some(w) = p_true.and_then(labels::correction_weight) {
                    self.hindsight(&targets, LabelSource::HindsightCorrection, w)
                        .await;
                }
            }
            AgentEvent::ContextChanged {
                session, reason, ..
            } if reason == "rewind" => {
                let targets = self.turns.rewind(session);
                self.hindsight(&targets, LabelSource::HindsightRewind, labels::W_REWIND)
                    .await;
            }
            AgentEvent::TurnFinished {
                session,
                stop_reason,
                ..
            } => {
                let targets = self.turns.cancelled(session, Utc::now());
                if stop_reason == "cancelled" {
                    self.hindsight(
                        &targets,
                        LabelSource::HindsightInterrupt,
                        labels::W_INTERRUPT,
                    )
                    .await;
                }
            }
            AgentEvent::ToolCallStarted {
                session,
                call_id,
                name,
                ..
            } if name == "ask_user" => {
                self.ask_calls.entry(session).or_default().push(call_id);
            }
            AgentEvent::ToolCallFinished {
                call_id, output, ..
            } => {
                if let Some(pc) = self.awaiting_output.remove(&call_id)
                    && let Payload::Ask(a) = &pc.payload
                    && let Some((label, _)) = labels::ask_choice_from_output(&a.questions, &output)
                {
                    self.owner_answered(&pc, &label, Utc::now()).await;
                }
            }
            _ => {}
        }
    }
}

impl Message<GraceExpired> for Double {
    type Reply = ();

    async fn handle(&mut self, m: GraceExpired, _: &mut Context<Self, ()>) {
        self.act(&m.0).await;
    }
}

impl Message<TakeOver> for Double {
    type Reply = bool;

    async fn handle(&mut self, m: TakeOver, _: &mut Context<Self, bool>) -> bool {
        let Some(pc) = self.pending.get_mut(&m.0) else {
            return false;
        };
        let running = !pc.acted && !pc.taken_over && pc.grace.is_some();
        if let Some(h) = pc.grace.take() {
            h.abort();
        }
        pc.taken_over = true;
        running
    }
}

impl Message<Status> for Double {
    type Reply = Result<DoubleStatus, std::convert::Infallible>;

    async fn handle(&mut self, _: Status, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(self.status().await)
    }
}

impl Message<Pause> for Double {
    type Reply = Result<DoubleStatus, std::convert::Infallible>;

    async fn handle(&mut self, m: Pause, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.paused = m.0;
        Ok(self.status().await)
    }
}

impl Message<crate::sched::SettingsChanged> for Double {
    type Reply = ();

    async fn handle(&mut self, m: crate::sched::SettingsChanged, _: &mut Context<Self, ()>) {
        self.cfg = m.0;
    }
}

impl Message<SetConfig> for Double {
    type Reply = ();

    async fn handle(&mut self, m: SetConfig, _: &mut Context<Self, ()>) {
        self.cfg = m.0;
    }
}

impl Message<crate::events::DoubleVersionActivated> for Double {
    type Reply = ();

    async fn handle(
        &mut self,
        m: crate::events::DoubleVersionActivated,
        _: &mut Context<Self, ()>,
    ) {
        self.active = load_active(&self.store, &self.rt.data_dir).await;
        tracing::info!(version = %m.version, active = %self.active.id, "double: version activated");
    }
}

impl Message<Classes> for Double {
    type Reply = Vec<DoubleClass>;

    async fn handle(&mut self, _: Classes, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let mut out = Vec::new();
        for c in self.store.classes().await.unwrap_or_default() {
            out.push(self.class_view(&c).await);
        }
        out
    }
}

impl Message<ClassDetail> for Double {
    type Reply = Result<DoubleClassDetail, String>;

    async fn handle(&mut self, m: ClassDetail, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let row = self
            .store
            .class(&m.0)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("no class {:?}", m.0))?;
        let class = self.class_view(&row).await;
        let epoch = DateTime::<Utc>::UNIX_EPOCH;
        let current = ladder::ledger(&self.store, Some(&m.0), false, epoch)
            .await
            .map_err(|e| e.to_string())?;
        let baseline = ladder::ledger(&self.store, Some(&m.0), true, epoch)
            .await
            .map_err(|e| e.to_string())?;
        let mut examples = Vec::new();
        for e in self
            .store
            .examples_of_class(&m.0, 50)
            .await
            .map_err(|e| e.to_string())?
        {
            let ls: Vec<(LabelSource, String, f32)> = self
                .store
                .labels(&e.id)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|l| (l.source, l.choice, l.weight))
                .collect();
            let preds = self.store.predictions(&e.id).await.unwrap_or_default();
            let live = preds.iter().find(|p| p.version != BASELINE);
            examples.push(DoubleExample {
                id: e.id.clone(),
                question_id: e.question_id,
                asked_at: e.asked_at.to_rfc3339(),
                card_excerpt: e.card_text.chars().take(predict::EXCERPT_CHARS).collect(),
                options: e.options,
                chose: ladder::summarise(&ls, false).0,
                predicted: live.map(|p| p.choice.clone()),
                outcome: live.map_or(Outcome::Unlabelled, |p| p.outcome),
            });
        }
        let recent = self.ledger(Some(&m.0), false).await;
        Ok(DoubleClassDetail {
            promote_hint: ladder::promote_hint(class.rung, class.cap, &recent),
            class,
            curve: ladder::curve(&current, &baseline, row_median(&row)),
            examples,
        })
    }
}

fn row_median(c: &ClassRow) -> u32 {
    ClassStats::from_json(&c.stats).median_answer_ms
}

impl Message<Forget> for Double {
    type Reply = Result<u32, String>;

    async fn handle(&mut self, m: Forget, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let pool = self.store.pool();
        let n = match m.0 {
            ForgetTarget::Class { key } => {
                let n = sqlx::query("DELETE FROM examples WHERE class = ?")
                    .bind(&key)
                    .execute(pool)
                    .await
                    .map_err(|e| e.to_string())?
                    .rows_affected();
                if let Ok(Some(mut c)) = self.store.class(&key).await {
                    c.n = 0;
                    c.rung = 0;
                    c.stats = serde_json::json!({});
                    c.updated_at = Utc::now();
                    self.store.put_class(&c).await.map_err(|e| e.to_string())?;
                }
                n
            }
            ForgetTarget::Examples { ids } => {
                let mut n = 0;
                for id in ids {
                    n += sqlx::query("DELETE FROM examples WHERE id = ? OR question_id = ?")
                        .bind(&id)
                        .bind(&id)
                        .execute(pool)
                        .await
                        .map_err(|e| e.to_string())?
                        .rows_affected();
                }
                n
            }
        };
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }
}

impl Message<SetCap> for Double {
    type Reply = Result<DoubleClass, String>;

    async fn handle(&mut self, m: SetCap, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let mut c = self
            .store
            .class(&m.class)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("no class {:?}", m.class))?;
        c.mutating_opt_in = m.mutating_opt_in;
        let (hard, _) = ladder::hard_cap(&self.cfg.ladder.caps, &c.key, c.mutating_opt_in);
        c.cap = m.rung.min(hard).min(3);
        c.rung = c.rung.min(c.cap);
        c.updated_at = Utc::now();
        self.store.put_class(&c).await.map_err(|e| e.to_string())?;
        Ok(self.class_view(&c).await)
    }
}

impl Message<Republish> for Double {
    type Reply = ();

    async fn handle(&mut self, _: Republish, _: &mut Context<Self, ()>) {
        let evs: Vec<DoublePredicted> = self
            .pending
            .values()
            .filter(|pc| !pc.acted)
            .filter_map(|pc| pc.predicted.clone())
            .collect();
        for ev in evs {
            self.rt.publish(ev).await;
        }
    }
}

impl Message<ListAttention> for Double {
    type Reply = Vec<AttentionItem>;

    async fn handle(
        &mut self,
        _: ListAttention,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let now = Utc::now();
        self.acted.retain(|a| now - a.at <= ACTED_TTL);
        let mut out: Vec<AttentionItem> = self
            .pending
            .values()
            .filter(|pc| pc.grace_until.is_some() && !pc.acted && !pc.taken_over)
            .filter_map(|pc| self.item(pc, false))
            .collect();
        out.extend(self.acted.iter().rev().map(|a| a.item.clone()));
        out
    }
}

// --- the handle other crates hold --------------------------------------

/// The actor's handle as the chat tools (`tool::Seams`) and the roster inbox
/// (`roster::attention::Source`) see it: every method is one `ask`, the
/// training ones go to the scheduler (`sched::ACTOR`).
#[derive(Clone)]
pub struct Handle(pub ActorRef<Double>);

fn sched_actor() -> anyhow::Result<ActorRef<crate::sched::Scheduler>> {
    ActorRef::<crate::sched::Scheduler>::lookup(crate::sched::ACTOR)?
        .ok_or_else(|| anyhow::anyhow!("double scheduler is not running"))
}

#[async_trait::async_trait]
impl crate::tool::Seams for Handle {
    async fn status(&self) -> anyhow::Result<DoubleStatus> {
        Ok(self.0.ask(Status).await?)
    }
    async fn classes(&self) -> anyhow::Result<Vec<DoubleClass>> {
        Ok(self.0.ask(Classes).await?)
    }
    async fn class(&self, key: &str) -> anyhow::Result<DoubleClassDetail> {
        self.0
            .ask(ClassDetail(key.to_owned()))
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
    async fn train(
        &self,
        tier: crate::types::Tier,
        venue: crate::types::Venue,
    ) -> anyhow::Result<RunId> {
        sched_actor()?
            .ask(crate::sched::Train { tier, venue })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
    async fn pause(&self, on: bool) -> anyhow::Result<DoubleStatus> {
        Ok(self.0.ask(Pause(on)).await?)
    }
    async fn forget(&self, target: ForgetTarget) -> anyhow::Result<u32> {
        self.0
            .ask(Forget(target))
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
    async fn rollback(&self, version: &str) -> anyhow::Result<DoubleStatus> {
        sched_actor()?
            .ask(crate::sched::Rollback(version.to_owned()))
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
    async fn set_cap(
        &self,
        class: &str,
        rung: u8,
        mutating_opt_in: bool,
    ) -> anyhow::Result<DoubleClass> {
        self.0
            .ask(SetCap {
                class: class.to_owned(),
                rung,
                mutating_opt_in,
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}

#[async_trait::async_trait]
impl roster::attention::Source for Handle {
    async fn items(&self) -> Vec<AttentionItem> {
        self.0.ask(ListAttention).await.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use parking_lot::Mutex;
    use tools::approval::RequestApproval;
    use tools::{Approval, ApprovalId, Resolve, Risk};

    use super::*;
    use crate::predict::tests::FakeOracle;

    /// kameo's registry is process-global: the actor tests run one at a time.
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Collects every `DoublePredicted` / `DoubleAnswered` / `ApprovalResolved` on the bus.
    #[derive(Default)]
    struct Probe {
        predicted: Mutex<Vec<DoublePredicted>>,
        answered: Mutex<Vec<DoubleAnswered>>,
        resolved: Mutex<Vec<ApprovalResolved>>,
    }

    struct ProbeActor(Arc<Probe>);

    impl kameo::Actor for ProbeActor {
        type Args = Self;
        type Error = std::convert::Infallible;
        async fn on_start(a: Self, _: ActorRef<Self>) -> Result<Self, Self::Error> {
            Ok(a)
        }
    }

    impl Message<DoublePredicted> for ProbeActor {
        type Reply = ();
        async fn handle(&mut self, m: DoublePredicted, _: &mut Context<Self, ()>) {
            self.0.predicted.lock().push(m);
        }
    }

    impl Message<DoubleAnswered> for ProbeActor {
        type Reply = ();
        async fn handle(&mut self, m: DoubleAnswered, _: &mut Context<Self, ()>) {
            self.0.answered.lock().push(m);
        }
    }

    impl Message<ApprovalResolved> for ProbeActor {
        type Reply = ();
        async fn handle(&mut self, m: ApprovalResolved, _: &mut Context<Self, ()>) {
            self.0.resolved.lock().push(m);
        }
    }

    /// Barrier message: since `Double` handles messages sequentially, an `ask(Sync)`
    /// completes only after any in-flight event handler (`put_label`, `rescore`, `reladder`)
    /// has finished writing to the store.
    struct Sync;

    impl Message<Sync> for Double {
        type Reply = ();

        async fn handle(&mut self, _: Sync, _: &mut Context<Self, ()>) {}
    }

    struct Harness {
        rt: Runtime,
        store: Store,
        double: ActorRef<Double>,
        approval: ActorRef<Approval>,
        probe: Arc<Probe>,
        _probe_actor: ActorRef<ProbeActor>,
        _dir: tempfile::TempDir,
        _guard: tokio::sync::MutexGuard<'static, ()>,
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            // Runs before `_guard` drops: if a test panicked before `stop()`, kill the
            // actors and clear kameo's process-global registry so its dropped tokio runtime
            // (which aborts tasks without running `on_stop` / `unregister_actor`) cannot
            // cascade into `NameAlreadyRegistered` for later tests.
            self.double.kill();
            self.approval.kill();
            self._probe_actor.kill();
            self.rt.bus.kill();
            let mut reg = kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            reg.remove(DOUBLE_ACTOR);
            reg.remove(tools::APPROVAL_ACTOR);
        }
    }

    impl Harness {
        async fn new(oracle: Arc<FakeOracle>, grace_secs: u32) -> Self {
            let guard = SERIAL.lock().await;
            let dir = tempfile::tempdir().unwrap();
            let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
            let store = Store::open(&crate::store::path(dir.path())).await.unwrap();
            let cfg = DoubleConfig {
                enabled: true,
                ladder: crate::config::Ladder {
                    grace_secs,
                    ..Default::default()
                },
                ..Default::default()
            };
            // A test that panicked before `stop` (or inside `Harness::new`) may leave
            // actors in kameo's process-global registry: kill any live stale actor and
            // remove orphaned names whose tokio runtime dropped without `unregister_actor`.
            if let Ok(Some(stale)) = ActorRef::<Approval>::lookup(tools::APPROVAL_ACTOR) {
                stale.kill();
                stale.wait_for_shutdown().await;
            }
            if let Ok(Some(stale)) = ActorRef::<Double>::lookup(DOUBLE_ACTOR) {
                stale.kill();
                stale.wait_for_shutdown().await;
            }
            {
                let mut reg = kameo::registry::ACTOR_REGISTRY
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                reg.remove(tools::APPROVAL_ACTOR);
                reg.remove(DOUBLE_ACTOR);
            }
            let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(30)));
            approval.register(tools::APPROVAL_ACTOR).unwrap();
            let probe = Arc::new(Probe::default());
            let pa = ProbeActor::spawn(ProbeActor(probe.clone()));
            rt.subscribe::<ProbeActor, DoublePredicted>(&pa).await;
            rt.subscribe::<ProbeActor, DoubleAnswered>(&pa).await;
            rt.subscribe::<ProbeActor, ApprovalResolved>(&pa).await;
            let double = start(&rt, store.clone(), cfg, oracle).await.unwrap();
            Self {
                rt,
                store,
                double,
                approval,
                probe,
                _probe_actor: pa,
                _dir: dir,
                _guard: guard,
            }
        }

        /// Wait until any in-flight message handler on `Double` has completed.
        async fn sync(&self) {
            self.double.ask(Sync).await.unwrap();
        }

        /// The example's labels once at least `n` exist and `Double` has finished the
        /// handler that wrote them (including `rescore` and `reladder`).
        async fn labels_when(&self, example_id: &str, n: usize) -> Vec<crate::store::LabelRow> {
            for _ in 0..200 {
                let l = self.store.labels(example_id).await.unwrap_or_default();
                if l.len() >= n {
                    self.sync().await;
                    return self.store.labels(example_id).await.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("labels for {example_id} not written in 5 s");
        }

        /// The example row for a card once it exists and `Double` has finished handling it.
        async fn example_when(&self, question_id: &str) -> ExampleRow {
            for _ in 0..200 {
                if let Ok(Some(e)) = self.store.example_for_question(question_id).await {
                    self.sync().await;
                    return e;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("example for {question_id} not written in 5 s");
        }

        /// Seed a class at `rung` (cap 2) so the ladder acts on the next card.
        async fn seed(&self, key: &str, rung: u8) {
            self.store
                .put_class(&ClassRow {
                    key: key.into(),
                    kind: CardKind::Approval,
                    rung,
                    cap: 2,
                    mutating_opt_in: false,
                    n: 0,
                    stats: serde_json::json!({}),
                    updated_at: Utc::now(),
                })
                .await
                .unwrap();
        }

        /// Raise a real approval through the approval actor; returns its id once predicted.
        /// Risk: `read_file` read-only, `rm -rf` destructive, else mutating.
        async fn raise(
            &self,
            session: SessionId,
            tool: &str,
            args: serde_json::Value,
        ) -> ApprovalId {
            let before = self.probe.predicted.lock().len();
            let risk = if tool == "read_file" {
                Risk::ReadOnly
            } else if args["command"]
                .as_str()
                .is_some_and(|c| c.starts_with("rm -rf"))
            {
                Risk::Destructive
            } else {
                Risk::Mutating
            };
            // `tell`: the reply is delegated to the resolution, which the test drives later.
            self.approval
                .tell(RequestApproval {
                    session,
                    tool: tool.into(),
                    args,
                    risk,
                    call_id: None,
                    always_ask: None,
                    secret_reads: Vec::new(),
                    root_session: None,
                })
                .await
                .unwrap();
            let id = wait_for(|| {
                let p = self.probe.predicted.lock();
                (p.len() > before).then(|| p[before].question_id.clone())
            })
            .await;
            ApprovalId(uuid::Uuid::parse_str(&id).unwrap())
        }

        async fn stop(self) {
            self.double.stop_gracefully().await.unwrap();
            self.double.wait_for_shutdown().await;
            self.approval.kill();
            self.approval.wait_for_shutdown().await;
        }
    }

    async fn wait_for<T>(mut f: impl FnMut() -> Option<T>) -> T {
        for _ in 0..200 {
            if let Some(v) = f() {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("condition not met in 5 s");
    }

    fn oracle(allow: f32) -> Arc<FakeOracle> {
        Arc::new(FakeOracle::new(
            vec![allow, 1.0 - allow - 0.05, 0.05],
            Some(vec![1.0, 0.0, 0.0]),
        ))
    }

    /// 01a25f61-818e: a slow decision engine must not hold the actor's mailbox. While
    /// `correction_p` waits on it, a cheap query is still answered, and the slow ask
    /// ends as `None` (uncached) at the oracle limit, not after the engine returns.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_correction_oracle_does_not_block_the_mailbox() {
        let o = oracle(0.9);
        *o.delay.lock() = Duration::from_secs(5);
        let h = Harness::new(o.clone(), 30).await;
        let slow = {
            let double = h.double.clone();
            tokio::spawn(async move {
                double
                    .ask(CorrectionCheck("no, use staging".to_owned()))
                    .await
            })
        };
        // Let the slow ask reach the actor first.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = std::time::Instant::now();
        h.double.ask(Status).await.unwrap();
        let waited = started.elapsed();
        assert!(
            waited < Duration::from_secs(1),
            "a second message waited {waited:?} behind the slow oracle"
        );
        let first = slow.await.unwrap().unwrap();
        assert_eq!(first, None, "a timed-out oracle must not answer");
        // Nothing was cached: once the engine is fast again the same text is answered.
        *o.delay.lock() = Duration::ZERO;
        let again = h
            .double
            .ask(CorrectionCheck("no, use staging".to_owned()))
            .await
            .unwrap();
        assert_eq!(again, Some(true), "the timeout must not be cached");
        h.stop().await;
    }

    /// 01a2589c-da59: an oracle error is "could not answer" (`None`, the caller's cue
    /// fallback) and is never cached as P = 0; the next ask reaches the oracle again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn correction_oracle_error_is_not_cached() {
        let o = oracle(0.9);
        o.fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
        let h = Harness::new(o, 30).await;
        let text = "no, use the staging relay".to_owned();
        let first = h.double.ask(CorrectionCheck(text.clone())).await.unwrap();
        assert_eq!(first, None, "an errored oracle must not answer");
        let second = h.double.ask(CorrectionCheck(text)).await.unwrap();
        assert_eq!(second, Some(true), "the error must not be cached");
        h.stop().await;
    }

    /// L0: a card is predicted (both ledger rows before the chip), the owner answers, the
    /// label lands as `direct`, the outcome is scored, the class statistics move.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn predicts_then_labels_from_the_bus() {
        let h = Harness::new(oracle(0.8), 30).await;
        let s = SessionId::new();
        let id = h
            .raise(s, "shell", serde_json::json!({"command": "git push"}))
            .await;
        let ev = h.probe.predicted.lock()[0].clone();
        assert_eq!(ev.class, "approval:shell:mutating:git push:root");
        assert_eq!(ev.choice, ALLOW);
        assert_eq!(ev.rung, 0);
        assert_eq!(ev.version, V0);
        assert!(ev.will_act_at.is_none());
        let ex = h
            .store
            .example_for_question(&id.0.to_string())
            .await
            .unwrap()
            .unwrap();
        assert!(ex.card_text.starts_with(
            "git push\nclass: approval:shell:mutating:git push:root\nrequester: root"
        ));
        assert_eq!(ex.embedding, Some(vec![1.0, 0.0, 0.0]));
        let preds = h.store.predictions(&ex.id).await.unwrap();
        assert_eq!(preds.len(), 2);
        assert!(preds.iter().any(|p| p.version == BASELINE));
        assert!(
            preds
                .iter()
                .all(|p| p.outcome == Outcome::Unlabelled && !p.acted)
        );
        // The owner denies: a wrong direct label.
        assert!(
            h.approval
                .ask(Resolve {
                    id,
                    decision: Decision::Deny
                })
                .await
                .unwrap()
        );
        wait_for(|| (!h.probe.resolved.lock().is_empty()).then_some(())).await;
        let labels = h.labels_when(&ex.id, 1).await;
        assert_eq!(labels[0].source, LabelSource::Direct);
        assert_eq!(labels[0].choice, DENY);
        assert_eq!(labels[0].weight, 1.0);
        let preds = h.store.predictions(&ex.id).await.unwrap();
        assert!(preds.iter().all(|p| p.outcome == Outcome::Wrong));
        let class = h.store.class(&ev.class).await.unwrap().unwrap();
        assert_eq!(class.n, 1);
        let stats = ClassStats::from_json(&class.stats);
        assert_eq!(stats.histogram.get(DENY), Some(&1));
        assert_eq!(stats.last_30d.as_ref().unwrap().n, 1);
        // Status and classes read the same rows.
        let st = h.double.ask(Status).await.unwrap();
        assert_eq!(st.kpis.n, 1);
        assert_eq!(st.baseline.n, 1);
        assert_eq!(st.kpis.accuracy, 0.0);
        let cs = h.double.ask(Classes).await.unwrap();
        assert_eq!(cs.len(), 1);
        assert_eq!(
            cs[0].cap_reason.as_deref(),
            Some("mutating — opt in to allow L2")
        );
        let d = h.double.ask(ClassDetail(ev.class.clone())).await.unwrap();
        assert_eq!(d.examples.len(), 1);
        assert_eq!(d.examples[0].chose.as_deref(), Some(DENY));
        assert_eq!(d.examples[0].outcome, Outcome::Wrong);
        assert_eq!(d.curve.len(), 1);
        h.stop().await;
    }

    /// L2 on a read-only class: the grace runs, expires, the double answers through
    /// `ResolveBy { by: Double }`; the ledger row is `acted` and was written first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn acts_at_l2_after_grace() {
        let h = Harness::new(oracle(0.9), 1).await;
        h.seed("approval:read_file:read_only:root", 2).await;
        let s = SessionId::new();
        let id = h
            .raise(s, "read_file", serde_json::json!({"path": "/tmp/x"}))
            .await;
        let ev = h.probe.predicted.lock()[0].clone();
        assert_eq!(ev.rung, 2);
        assert!(ev.will_act_at.is_some());
        // In grace: the inbox shows a take-over row.
        let items = h.double.ask(ListAttention).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, AttentionKind::Double);
        assert_eq!(items[0].approval, Some(id));
        assert!(items[0].title.contains("take over"), "{}", items[0].title);
        // 207 E5: no countdown in the title (it changed every derive); the
        // deadline is `deadline_ms`.
        assert!(
            !items[0].title.contains(" s — "),
            "countdown in the title: {}",
            items[0].title
        );
        assert!(items[0].deadline_ms.is_some());
        assert_eq!(items[0].detail, ev.will_act_at);
        wait_for(|| (!h.probe.answered.lock().is_empty()).then_some(())).await;
        let a = h.probe.answered.lock()[0].clone();
        assert_eq!(a.question_id, id.0.to_string());
        assert_eq!(a.choice, ALLOW);
        wait_for(|| (!h.probe.resolved.lock().is_empty()).then_some(())).await;
        let r = h.probe.resolved.lock()[0].clone();
        assert_eq!(r.decision, Decision::Allow);
        assert!(!r.timed_out);
        let ex = h
            .store
            .example_for_question(&id.0.to_string())
            .await
            .unwrap()
            .unwrap();
        let preds = h.store.predictions(&ex.id).await.unwrap();
        let live = preds.iter().find(|p| p.version == V0).unwrap();
        assert!(live.acted);
        assert!(live.grace_until.is_some());
        // No direct label: the double's own answer is not the owner's.
        assert!(h.store.labels(&ex.id).await.unwrap().is_empty());
        // The inbox now shows "answered for you".
        let items = h.double.ask(ListAttention).await.unwrap();
        assert_eq!(items.len(), 1);
        assert!(
            items[0].title.starts_with("double answered Allow"),
            "{}",
            items[0].title
        );
        // Taking over an already-answered card is a no-op.
        assert!(!h.double.ask(TakeOver(id.0.to_string())).await.unwrap());
        h.stop().await;
    }

    /// The invariant (§14): with the prediction row gone, the grace expires and the double
    /// does NOT act — no acted answer without its prior prediction row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn never_acts_without_a_prediction_row() {
        let h = Harness::new(oracle(0.9), 1).await;
        h.seed("approval:read_file:read_only:root", 2).await;
        let s = SessionId::new();
        let id = h
            .raise(s, "read_file", serde_json::json!({"path": "/tmp/x"}))
            .await;
        let ex = h
            .store
            .example_for_question(&id.0.to_string())
            .await
            .unwrap()
            .unwrap();
        sqlx::query("DELETE FROM predictions WHERE example_id = ?")
            .bind(&ex.id)
            .execute(h.store.pool())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1_600)).await;
        assert!(h.probe.answered.lock().is_empty());
        assert!(h.probe.resolved.lock().is_empty());
        // The card is still the owner's.
        assert!(
            h.approval
                .ask(Resolve {
                    id,
                    decision: Decision::Allow
                })
                .await
                .unwrap()
        );
        h.stop().await;
    }

    /// `double_take_over` cancels the grace; the owner's different answer is an override
    /// (weight 3) and demotes the class one rung at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn take_over_cancels_grace_and_override_demotes() {
        let h = Harness::new(oracle(0.9), 1).await;
        h.seed("approval:read_file:read_only:root", 2).await;
        let s = SessionId::new();
        let id = h
            .raise(s, "read_file", serde_json::json!({"path": "/tmp/x"}))
            .await;
        assert!(h.double.ask(TakeOver(id.0.to_string())).await.unwrap());
        assert!(!h.double.ask(TakeOver(id.0.to_string())).await.unwrap());
        assert!(!h.double.ask(TakeOver("nope".into())).await.unwrap());
        tokio::time::sleep(Duration::from_millis(1_300)).await;
        assert!(
            h.probe.answered.lock().is_empty(),
            "the double acted after a take-over"
        );
        assert!(
            h.approval
                .ask(Resolve {
                    id,
                    decision: Decision::Deny
                })
                .await
                .unwrap()
        );
        let ex = h
            .store
            .example_for_question(&id.0.to_string())
            .await
            .unwrap()
            .unwrap();
        let labels = h.labels_when(&ex.id, 1).await;
        assert_eq!(labels[0].source, LabelSource::Override);
        assert_eq!(labels[0].weight, 3.0);
        let class = h
            .store
            .class("approval:read_file:read_only:root")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(class.rung, 1, "override demotes one rung");
        let st = h.double.ask(Status).await.unwrap();
        assert_eq!(st.kpis.undo_rate_per_100, 0.0);
        // Agreeing after a take-over is a plain direct label and no demotion.
        let id2 = h
            .raise(s, "read_file", serde_json::json!({"path": "/tmp/y"}))
            .await;
        let ev = h.probe.predicted.lock()[1].clone();
        assert_eq!(ev.rung, 1);
        assert!(ev.will_act_at.is_none());
        assert!(
            h.approval
                .ask(Resolve {
                    id: id2,
                    decision: Decision::Allow
                })
                .await
                .unwrap()
        );
        let ex2 = h
            .store
            .example_for_question(&id2.0.to_string())
            .await
            .unwrap()
            .unwrap();
        let labels = h.labels_when(&ex2.id, 1).await;
        assert_eq!(labels[0].source, LabelSource::Direct);
        h.stop().await;
    }

    /// Hard caps hold on the live path: a destructive class seeded at L2 behaves as L1; `none`
    /// winning on an L2 class is L0 behaviour (no grace); a timed-out card gets a timeout label.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn caps_none_and_timeout() {
        let h = Harness::new(oracle(0.9), 1).await;
        h.seed("approval:shell:destructive:rm -rf:root", 2).await;
        let s = SessionId::new();
        let id = h
            .raise(s, "shell", serde_json::json!({"command": "rm -rf /tmp/x"}))
            .await;
        let ev = h.probe.predicted.lock()[0].clone();
        assert_eq!(ev.class, "approval:shell:destructive:rm -rf:root");
        assert_eq!(ev.rung, 1);
        assert!(ev.will_act_at.is_none());
        let class = h.store.class(&ev.class).await.unwrap().unwrap();
        assert_eq!((class.cap, class.rung), (1, 1));
        // `none` on top: a read-only L2 class still does not act.
        *h.probe.predicted.lock() = Vec::new();
        h.seed("approval:read_file:read_only:root", 2).await;
        let id2 = h
            .raise(s, "read_file", serde_json::json!({"path": "/tmp/x"}))
            .await;
        let ev2 = h.probe.predicted.lock()[0].clone();
        assert_eq!(ev2.rung, 2);
        assert!(ev2.will_act_at.is_some(), "confident → grace");
        assert!(h.double.ask(TakeOver(id2.0.to_string())).await.unwrap());
        // Timeout: resolve the first card by its deadline → a weak `timeout` label, outcome unlabelled.
        h.rt.publish(ApprovalResolved {
            id,
            decision: Decision::Deny,
            timed_out: true,
            dismissed: false,
            reason: None,
        })
        .await;
        let ex = h
            .store
            .example_for_question(&id.0.to_string())
            .await
            .unwrap()
            .unwrap();
        let labels = h.labels_when(&ex.id, 1).await;
        assert_eq!(labels[0].source, LabelSource::Timeout);
        assert_eq!(labels[0].weight, 0.25);
        let preds = h.store.predictions(&ex.id).await.unwrap();
        assert!(preds.iter().all(|p| p.outcome == Outcome::Unlabelled));
        h.stop().await;
    }

    /// `none` winning at L2 → L0 behaviour (muted chip, no grace).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn none_is_l0_behaviour() {
        let o = Arc::new(FakeOracle::new(vec![0.1, 0.1, 0.8], None));
        let h = Harness::new(o, 1).await;
        h.seed("approval:read_file:read_only:root", 2).await;
        let s = SessionId::new();
        let _id = h
            .raise(s, "read_file", serde_json::json!({"path": "/tmp/x"}))
            .await;
        let ev = h.probe.predicted.lock()[0].clone();
        assert_eq!(ev.choice, NONE);
        assert_eq!(ev.rung, 2, "the chip reports the class's rung");
        assert!(ev.will_act_at.is_none(), "but nothing acts");
        tokio::time::sleep(Duration::from_millis(1_300)).await;
        assert!(h.probe.answered.lock().is_empty());
        h.stop().await;
    }

    /// Asks: the owner's choice is read from the `ask_user` tool output when no `questions`
    /// table exists; a freeform ask is observed only; a multi-question set is observed only.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ask_labels_from_events_alone() {
        let h = Harness::new(oracle(0.7), 30).await;
        let s = SessionId::new();
        let q = |labels: &[&str]| Question {
            id: "mode".into(),
            question: "What now?".into(),
            options: labels
                .iter()
                .map(|l| tools::Choice {
                    label: (*l).into(),
                    description: None,
                })
                .collect(),
            recommended: None,
            if_yes: None,
            if_no: None,
        };
        let ask_id = tools::AskId(uuid::Uuid::now_v7());
        h.rt.publish(AgentEvent::ToolCallStarted {
            session: s,
            turn: runtime::TurnId::new(),
            call_id: "call-1".into(),
            name: "ask_user".into(),
            args: serde_json::json!({}),
        })
        .await;
        h.rt.publish(AskRequested {
            id: ask_id,
            session: s,
            questions: vec![q(&["Add to backlog", "Start now", "Discard"])],
        })
        .await;
        let ev = wait_for(|| h.probe.predicted.lock().first().cloned()).await;
        assert_eq!(ev.class, "ask:b9474647c6a4:root");
        assert_eq!(ev.kind, CardKind::Ask);
        assert_eq!(ev.choice, "Add to backlog");
        assert_eq!(ev.index, Some(0));
        h.rt.publish(AskResolved {
            id: ask_id,
            dismissed: false,
            timed_out: false,
            left_to_agent: false,
        })
        .await;
        h.rt.publish(AgentEvent::ToolCallFinished {
            session: s,
            turn: runtime::TurnId::new(),
            call_id: "call-1".into(),
            output: "mode: Start now\n{\"mode\":\"Start now\"}".into(),
            is_error: false,
            files: Vec::new(),
            mcp_app: None,
        })
        .await;
        let ex = h
            .store
            .example_for_question(&ask_id.0.to_string())
            .await
            .unwrap()
            .unwrap();
        let labels = h.labels_when(&ex.id, 1).await;
        assert_eq!(labels[0].choice, "Start now");
        assert_eq!(labels[0].source, LabelSource::Direct);
        // Freeform: example + no prediction.
        let free = tools::AskId(uuid::Uuid::now_v7());
        h.rt.publish(AskRequested {
            id: free,
            session: s,
            questions: vec![q(&[])],
        })
        .await;
        let ex = h.example_when(&free.0.to_string()).await;
        assert_eq!(ex.class, "ask:freeform:root");
        assert!(h.store.predictions(&ex.id).await.unwrap().is_empty());
        assert_eq!(h.probe.predicted.lock().len(), 1);
        h.stop().await;
    }

    /// 207: a dismissed approval and an ask left to the agent drop the card with no label; a
    /// later resolution of the same id finds no card and writes nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dismissed_and_left_drop_the_card_without_a_label() {
        let h = Harness::new(oracle(0.8), 30).await;
        let s = SessionId::new();
        let id = h
            .raise(s, "shell", serde_json::json!({"command": "git push"}))
            .await;
        h.rt.publish(ApprovalResolved {
            id,
            decision: Decision::Deny,
            timed_out: false,
            dismissed: true,
            reason: None,
        })
        .await;
        h.rt.publish(ApprovalResolved {
            id,
            decision: Decision::Deny,
            timed_out: false,
            dismissed: false,
            reason: None,
        })
        .await;
        let ex = h.example_when(&id.0.to_string()).await;
        let ask_id = tools::AskId(uuid::Uuid::now_v7());
        h.rt.publish(AskRequested {
            id: ask_id,
            session: s,
            questions: vec![Question {
                id: "mode".into(),
                question: "What now?".into(),
                options: ["Add to backlog", "Start now"]
                    .iter()
                    .map(|l| tools::Choice {
                        label: (*l).into(),
                        description: None,
                    })
                    .collect(),
                recommended: None,
                if_yes: None,
                if_no: None,
            }],
        })
        .await;
        wait_for(|| (h.probe.predicted.lock().len() == 2).then_some(())).await;
        h.rt.publish(AskResolved {
            id: ask_id,
            dismissed: false,
            timed_out: false,
            left_to_agent: true,
        })
        .await;
        // Had the card survived, this would write a `timeout` label.
        h.rt.publish(AskResolved {
            id: ask_id,
            dismissed: false,
            timed_out: true,
            left_to_agent: false,
        })
        .await;
        let ask_ex = h.example_when(&ask_id.0.to_string()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        h.sync().await;
        assert!(h.store.labels(&ex.id).await.unwrap().is_empty());
        assert!(h.store.labels(&ask_ex.id).await.unwrap().is_empty());
        h.stop().await;
    }

    /// 207: the double's row keeps the card's arrival as `at_ms` across reads, carries the
    /// grace end as `deadline_ms` while in grace, and drops it once answered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn item_at_and_deadline() {
        let h = Harness::new(oracle(0.9), 1).await;
        h.seed("approval:read_file:read_only:root", 2).await;
        let s = SessionId::new();
        h.raise(s, "read_file", serde_json::json!({"path": "/tmp/x"}))
            .await;
        let ev = h.probe.predicted.lock()[0].clone();
        let grace_end = chrono::DateTime::parse_from_rfc3339(ev.will_act_at.as_deref().unwrap())
            .unwrap()
            .timestamp_millis() as u64;
        let first = h.double.ask(ListAttention).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let second = h.double.ask(ListAttention).await.unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_eq!(first[0].at_ms, second[0].at_ms);
        assert!(first[0].at_ms <= grace_end);
        assert_eq!(first[0].deadline_ms, Some(grace_end));
        assert_eq!(first[0].waiting_since_ms, None);
        wait_for(|| (!h.probe.answered.lock().is_empty()).then_some(())).await;
        let answered = h.double.ask(ListAttention).await.unwrap();
        assert_eq!(answered.len(), 1);
        assert!(answered[0].title.starts_with("double answered"));
        assert_eq!(answered[0].deadline_ms, None);
        assert_eq!(answered[0].at_ms, first[0].at_ms);
        h.stop().await;
    }

    /// Hindsight: a rewind after the owner's `Allow` adds a 0.5 negative on that choice; a
    /// cancelled turn within 30 s adds a 0.25 one; neither touches an overridden decision.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hindsight_negatives() {
        let h = Harness::new(oracle(0.8), 30).await;
        let s = SessionId::new();
        h.rt.publish(AgentEvent::TurnStarted {
            session: s,
            turn: runtime::TurnId::new(),
            text: "push it".into(),
            model: "m".into(),
            turn_seq: 1,
            channel: None,
        })
        .await;
        let id = h
            .raise(s, "shell", serde_json::json!({"command": "git push"}))
            .await;
        assert!(
            h.approval
                .ask(Resolve {
                    id,
                    decision: Decision::Allow
                })
                .await
                .unwrap()
        );
        let ex = h
            .store
            .example_for_question(&id.0.to_string())
            .await
            .unwrap()
            .unwrap();
        h.labels_when(&ex.id, 1).await;
        h.rt.publish(AgentEvent::ContextChanged {
            session: s,
            revision: "2".into(),
            reason: "rewind".into(),
        })
        .await;
        let labels = h.labels_when(&ex.id, 2).await;
        let hs = labels
            .iter()
            .find(|l| l.source == LabelSource::HindsightRewind)
            .unwrap();
        assert_eq!((hs.choice.as_str(), hs.weight), (ALLOW, 0.5));
        // The memory nets Allow to +0.5 (direct 1.0 − rewind 0.5).
        let mem = predict::memory(&h.store, "approval:shell:mutating:git push:root")
            .await
            .unwrap();
        assert_eq!(mem.len(), 1);
        assert_eq!(mem[0].votes, vec![(ALLOW.to_owned(), 0.5)]);
        // Interrupt on a second card.
        let id2 = h
            .raise(s, "shell", serde_json::json!({"command": "git push"}))
            .await;
        assert!(
            h.approval
                .ask(Resolve {
                    id: id2,
                    decision: Decision::Allow
                })
                .await
                .unwrap()
        );
        let ex2 = h
            .store
            .example_for_question(&id2.0.to_string())
            .await
            .unwrap()
            .unwrap();
        h.labels_when(&ex2.id, 1).await;
        h.rt.publish(AgentEvent::TurnFinished {
            session: s,
            turn: runtime::TurnId::new(),
            stop_reason: "cancelled".into(),
            usage: Default::default(),
            context: 0,
        })
        .await;
        let labels = h.labels_when(&ex2.id, 2).await;
        let hi = labels
            .iter()
            .find(|l| l.source == LabelSource::HindsightInterrupt)
            .unwrap();
        assert_eq!(hi.weight, 0.25);
        h.stop().await;
    }

    /// `pause` stops labels, not predictions; `forget` removes a class's rows; `set_cap`
    /// clamps to the hard cap.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_forget_set_cap() {
        let h = Harness::new(oracle(0.8), 30).await;
        let s = SessionId::new();
        let st = h.double.ask(Pause(true)).await.unwrap();
        assert!(st.paused);
        let id = h
            .raise(s, "shell", serde_json::json!({"command": "git push"}))
            .await;
        assert!(
            h.approval
                .ask(Resolve {
                    id,
                    decision: Decision::Allow
                })
                .await
                .unwrap()
        );
        wait_for(|| (!h.probe.resolved.lock().is_empty()).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        h.sync().await;
        let ex = h
            .store
            .example_for_question(&id.0.to_string())
            .await
            .unwrap()
            .unwrap();
        assert!(
            h.store.labels(&ex.id).await.unwrap().is_empty(),
            "paused: no label"
        );
        let key = "approval:shell:mutating:git push:root";
        let c = h
            .double
            .ask(SetCap {
                class: key.into(),
                rung: 3,
                mutating_opt_in: false,
            })
            .await
            .unwrap();
        assert_eq!(c.cap, 1, "mutating without opt-in is capped at L1");
        let c = h
            .double
            .ask(SetCap {
                class: key.into(),
                rung: 3,
                mutating_opt_in: true,
            })
            .await
            .unwrap();
        assert_eq!(c.cap, 2, "opted in: the configured read_only cap (2 in v1)");
        assert!(c.mutating_opt_in);
        let n = h
            .double
            .ask(Forget(ForgetTarget::Class { key: key.into() }))
            .await
            .unwrap();
        assert_eq!(n, 1);
        assert!(h.store.example(&ex.id).await.unwrap().is_none());
        let class = h.store.class(key).await.unwrap().unwrap();
        assert_eq!((class.n, class.rung), (0, 0));
        assert!(h.double.ask(ClassDetail("nope".into())).await.is_err());
        assert_eq!(
            h.double
                .ask(Forget(ForgetTarget::Examples {
                    ids: vec!["x".into()]
                }))
                .await
                .unwrap(),
            0
        );
        h.stop().await;
    }

    /// Republish re-sends `DoublePredicted` for the pending cards only.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn republish_pending() {
        let h = Harness::new(oracle(0.8), 30).await;
        let s = SessionId::new();
        let id = h
            .raise(s, "shell", serde_json::json!({"command": "git push"}))
            .await;
        let _id2 = h
            .raise(s, "shell", serde_json::json!({"command": "git status"}))
            .await;
        assert!(
            h.approval
                .ask(Resolve {
                    id,
                    decision: Decision::Allow
                })
                .await
                .unwrap()
        );
        let ex = h
            .store
            .example_for_question(&id.0.to_string())
            .await
            .unwrap()
            .unwrap();
        h.labels_when(&ex.id, 1).await;
        let before = h.probe.predicted.lock().len();
        h.double.tell(Republish).await.unwrap();
        let ev = wait_for(|| {
            let p = h.probe.predicted.lock();
            (p.len() == before + 1).then(|| p[before].clone())
        })
        .await;
        assert_eq!(ev.class, "approval:shell:mutating:git status:root");
        h.stop().await;
    }

    /// 210 §7.2: a human-only approval gets no card in the double: no prediction, no example.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn human_only_cards_are_never_seen() {
        let h = Harness::new(oracle(0.8), 30).await;
        let s = SessionId::new();
        h.approval
            .tell(tools::RequestHumanOnly(RequestApproval {
                session: s,
                tool: "share_publish".into(),
                args: serde_json::json!({"name": "demo"}),
                risk: Risk::Mutating,
                call_id: None,
                always_ask: None,
                secret_reads: Vec::new(),
                root_session: None,
            }))
            .await
            .unwrap();
        // The bus delivers in order: the human-only card was handled before this one.
        let id = h
            .raise(s, "shell", serde_json::json!({"command": "git push"}))
            .await;
        let predicted: Vec<String> = h
            .probe
            .predicted
            .lock()
            .iter()
            .map(|p| p.question_id.clone())
            .collect();
        assert_eq!(predicted, vec![id.0.to_string()]);
        h.stop().await;
    }

    /// 219 §2.3: an always-ask approval gets no card in the double: no prediction, no example.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn always_ask_cards_are_never_seen() {
        let h = Harness::new(oracle(0.8), 30).await;
        let s = SessionId::new();
        h.approval
            .tell(RequestApproval {
                session: s,
                tool: "shell".into(),
                args: serde_json::json!({"command": "git push"}),
                risk: Risk::Mutating,
                call_id: None,
                always_ask: Some(tools::AlwaysAskWhy::Entries {
                    entries: vec!["shell".into()],
                }),
                secret_reads: Vec::new(),
                root_session: None,
            })
            .await
            .unwrap();
        // The bus delivers in order: the always-ask card was handled before this one.
        let id = h
            .raise(s, "shell", serde_json::json!({"command": "git push"}))
            .await;
        let predicted: Vec<String> = h
            .probe
            .predicted
            .lock()
            .iter()
            .map(|p| p.question_id.clone())
            .collect();
        assert_eq!(predicted, vec![id.0.to_string()]);
        h.stop().await;
    }

    /// Secret-read approvals are never predicted or trained on by the double.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn secret_read_cards_are_never_seen() {
        let h = Harness::new(oracle(0.8), 30).await;
        let s = SessionId::new();
        h.approval
            .tell(RequestApproval {
                session: s,
                tool: "secret_show".into(),
                args: serde_json::json!({"ref": "prod.db.pass", "reason": "login"}),
                risk: Risk::ReadOnly,
                call_id: None,
                always_ask: None,
                secret_reads: vec![tools::secrets::SecretReadRef {
                    id: "vault:prod.db.pass".into(),
                    label: "prod.db.pass".into(),
                    source: tools::secrets::SecretSourceKind::Vault,
                    conn: None,
                }],
                root_session: Some(s),
            })
            .await
            .unwrap();
        let id = h
            .raise(s, "shell", serde_json::json!({"command": "git push"}))
            .await;
        let predicted: Vec<String> = h
            .probe
            .predicted
            .lock()
            .iter()
            .map(|p| p.question_id.clone())
            .collect();
        assert_eq!(predicted, vec![id.0.to_string()]);
        h.stop().await;
    }

    /// 239 §5.2: `EvaluateApprovalGroup` emits an L0 `none` prediction with `group_id` and
    /// eligible `member_ids`, excluding any `always_ask`, `human_only`, `secret_reads`, or
    /// `destructive` members, and ignoring destructive groups entirely.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn evaluate_approval_group_emits_l0_none_and_excludes_protected_members() {
        let h = Harness::new(oracle(0.8), 30).await;
        let s = SessionId::new();

        // Raise 2 normal mutating approvals + 1 always_ask + 1 secret_read
        let ok1 = h
            .raise(
                s,
                "shell",
                serde_json::json!({"command": "cargo test -p tools"}),
            )
            .await;
        let ok2 = h
            .raise(
                s,
                "shell",
                serde_json::json!({"command": "cargo test -p agent"}),
            )
            .await;
        h.approval
            .tell(RequestApproval {
                session: s,
                tool: "shell".into(),
                args: serde_json::json!({"command": "git push"}),
                risk: Risk::Mutating,
                call_id: None,
                always_ask: Some(tools::AlwaysAskWhy::Entries {
                    entries: vec!["shell".into()],
                }),
                secret_reads: Vec::new(),
                root_session: Some(s),
            })
            .await
            .unwrap();
        h.approval
            .tell(RequestApproval {
                session: s,
                tool: "shell".into(),
                args: serde_json::json!({"command": "curl {{secret:API}}"}),
                risk: Risk::Mutating,
                call_id: None,
                always_ask: None,
                secret_reads: vec![tools::secrets::SecretReadRef {
                    id: "vault:API".into(),
                    label: "API".into(),
                    source: tools::secrets::SecretSourceKind::Vault,
                    conn: None,
                }],
                root_session: Some(s),
            })
            .await
            .unwrap();

        let pending = h.approval.ask(tools::PendingApprovals).await.unwrap();
        let all_ids: Vec<tools::ApprovalId> = pending.iter().map(|p| p.id).collect();
        assert_eq!(all_ids.len(), 4);
        let always_ask_id = pending.iter().find(|p| p.always_ask).unwrap().id;
        let secret_id = pending
            .iter()
            .find(|p| !p.secret_reads.is_empty())
            .unwrap()
            .id;

        // Destructive group is always ignored
        let destructive = h
            .double
            .ask(EvaluateApprovalGroup(ApprovalGroupDescriptor {
                group_id: "group:dest".into(),
                session: s,
                tool: "shell".into(),
                risk: Risk::Destructive,
                member_ids: vec![ok1, ok2],
                flagged_ids: Vec::new(),
            }))
            .await
            .unwrap();
        assert!(destructive.is_none());

        // Group containing only always_ask/secret_read yields None
        let only_protected = h
            .double
            .ask(EvaluateApprovalGroup(ApprovalGroupDescriptor {
                group_id: "group:prot".into(),
                session: s,
                tool: "shell".into(),
                risk: Risk::Mutating,
                member_ids: vec![always_ask_id, secret_id],
                flagged_ids: Vec::new(),
            }))
            .await
            .unwrap();
        assert!(only_protected.is_none());

        // Mixed group strips always_ask & secret_read, emits L0 none for the eligible members
        let pred = h
            .double
            .ask(EvaluateApprovalGroup(ApprovalGroupDescriptor {
                group_id: "group:shell:1".into(),
                session: s,
                tool: "shell".into(),
                risk: Risk::Mutating,
                member_ids: all_ids,
                flagged_ids: vec![ok2, always_ask_id],
            }))
            .await
            .unwrap()
            .expect("group prediction");
        assert_eq!(pred.question_id, "group:shell:1");
        assert_eq!(pred.group_id.as_deref(), Some("group:shell:1"));
        assert_eq!(pred.kind, CardKind::ApprovalGroup);
        assert_eq!(pred.choice, NONE);
        assert_eq!(pred.rung, 0);
        assert_eq!(pred.class, "approval_group:shell:mutating:root");
        assert_eq!(pred.member_ids.len(), 2);
        assert!(pred.member_ids.contains(&ok1.0.to_string()));
        assert!(pred.member_ids.contains(&ok2.0.to_string()));
        assert!(!pred.member_ids.contains(&always_ask_id.0.to_string()));
        assert!(!pred.member_ids.contains(&secret_id.0.to_string()));

        // Class row was discovered at L0 in the store
        let row = h
            .store
            .class("approval_group:shell:mutating:root")
            .await
            .unwrap()
            .expect("class row created");
        assert_eq!(row.kind, CardKind::ApprovalGroup);
        assert_eq!(row.rung, 0);

        h.stop().await;
    }

    /// Dropping a `Harness` without calling `stop()` (as happens when a test panics)
    /// must not leave `APPROVAL_ACTOR` or `DOUBLE_ACTOR` orphaned in kameo's global
    /// registry to cascade into `NameAlreadyRegistered` for later tests.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropped_harness_does_not_leak_actor_names() {
        let h = Harness::new(oracle(0.8), 30).await;
        drop(h);
        let h2 = Harness::new(oracle(0.8), 30).await;
        h2.stop().await;
    }
}
