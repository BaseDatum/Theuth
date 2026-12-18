//! "Brief me" (design 248 §5, §6.3; build contract `248-briefme-contract.md`): a spoken walk of
//! the attention queue. The [`BRIEFING_ACTOR`] actor ([`Briefing`]) owns every briefing; Rust
//! callers (talk, channel crates) use the messages below, clients the `briefing_*` RPCs
//! ([`rpc_module`]). Both go through the same [`engine::Engine`].
//!
//! Tests and lane 5's e2e build an engine without the runtime: [`engine::Engine::new`] over
//! [`engine::Deps`] (an injected [`ports::AttentionSource`], [`ports::ActionSink`],
//! [`ports::Clock`] and [`ports::AnswerClassifier`]), or the actor via [`Briefing::new`].

pub mod classify;
pub mod clauses;
pub mod engine;
pub mod live;
pub mod ports;
pub mod script;
pub mod store;
pub mod wire;

mod rpc;

pub use rpc::rpc_module;
pub use wire::*;

use engine::{Deps, Engine};
use kameo::Actor;
use kameo::actor::Spawn as _;
use kameo::message::{Context, Message};
use runtime::Runtime;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Registry name of the [`Briefing`] actor.
pub const BRIEFING_ACTOR: &str = "briefing";

/// When to walk the `when_you_can` lane after the stopped one.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WalkWhenYouCan {
    /// Say the boundary and wait for "keep going".
    #[default]
    Ask,
    /// Walk on without asking.
    Always,
    /// Stop after the stopped lane.
    Never,
}

/// `briefing:` config section (contract §6).
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct BriefingConfig {
    /// `false`: no actor; `briefing_*` answers "briefing is disabled".
    pub enabled: bool,
    /// D8: one small-model polish pass per item; the validator falls back to the template.
    pub polish: bool,
    /// Overview word budget.
    pub overview_words: u32,
    /// Per-item word budget.
    pub item_words: u32,
    /// Below this classifier margin the answer is read back first (0.35 until calibrated on
    /// the first 50 labelled answers).
    pub readback_threshold: f32,
    /// Reversible actions are held this long so "undo" is a true revert.
    pub undo_ms: u64,
    /// A stopped briefing resumes within this long.
    pub resume_ms: u64,
    /// Skip the overview and start with the first item.
    pub skip_overview: bool,
    /// What to do after the stopped lane.
    pub walk_when_you_can: WalkWhenYouCan,
}

impl Default for BriefingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            polish: false,
            overview_words: 75,
            item_words: 75,
            readback_threshold: 0.35,
            undo_ms: 5_000,
            resume_ms: 1_800_000,
            skip_overview: false,
            walk_when_you_can: WalkWhenYouCan::Ask,
        }
    }
}

/// `ask` → [`BriefingStep`]: start (or resume) a briefing.
#[derive(Clone, Debug)]
pub struct Start(pub BriefingStart);

/// `ask` → [`BriefingStep`]: say the next thing.
#[derive(Clone, Debug)]
pub struct Next {
    /// The briefing.
    pub id: BriefingId,
}

/// `ask` → [`BriefingStep`]: an answer from the owner.
#[derive(Clone, Debug)]
pub struct Answer(pub BriefingAnswer);

/// `ask` → [`BriefingStep`]: revert the held action.
#[derive(Clone, Debug)]
pub struct Undo {
    /// The briefing.
    pub id: BriefingId,
}

/// `ask` → [`BriefingState`]: pause (resumable for `briefing.resume_ms`); commits the held action.
#[derive(Clone, Debug)]
pub struct Stop {
    /// The briefing.
    pub id: BriefingId,
}

/// `ask` → `Option<BriefingState>`; `None` id = the newest Running/Paused one.
#[derive(Clone, Debug)]
pub struct State {
    /// The briefing, or the newest live one.
    pub id: Option<BriefingId>,
}

/// `ask` → `()`: the client finished playing utterance `seq` (echo guard, undo clock).
#[derive(Clone, Debug)]
pub struct Heard {
    /// The briefing.
    pub id: BriefingId,
    /// The utterance played.
    pub seq: u32,
}

/// `ask` → `Vec<BriefingLogRow>`: the script log of one briefing.
#[derive(Clone, Debug)]
pub struct Log {
    /// The briefing.
    pub id: BriefingId,
}

/// `tell` (internal): commit held actions whose undo window passed.
#[derive(Clone, Copy, Debug)]
pub struct Tick;

/// The [`BRIEFING_ACTOR`] actor.
#[derive(Actor)]
pub struct Briefing {
    engine: Engine,
    rt: Option<Runtime>,
}

impl Briefing {
    /// An actor over `deps`; `rt` publishes [`BriefingEvent`]s when set.
    #[must_use]
    pub fn new(cfg: BriefingConfig, deps: Deps, rt: Option<Runtime>) -> Self {
        Self {
            engine: Engine::new(cfg, deps),
            rt,
        }
    }

    async fn after(&mut self, ctx: &Context<Self, impl kameo::reply::Reply>) {
        let events = self.engine.drain_events();
        if let Some(rt) = &self.rt {
            for e in events {
                rt.publish(e).await;
            }
        }
        if let Some(deadline) = self.engine.next_deadline() {
            let me = ctx.actor_ref().clone();
            let now = ports::SystemClock.now_ms();
            let wait = std::time::Duration::from_millis(deadline.saturating_sub(now) + 50);
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                let _ = me.tell(Tick).await;
            });
        }
    }
}

use ports::Clock as _;

impl Message<Start> for Briefing {
    type Reply = Result<BriefingStep, String>;
    async fn handle(&mut self, m: Start, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let r = self.engine.start(m.0).await;
        self.after(ctx).await;
        r
    }
}

impl Message<Next> for Briefing {
    type Reply = Result<BriefingStep, String>;
    async fn handle(&mut self, m: Next, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let r = self.engine.next(&m.id).await;
        self.after(ctx).await;
        r
    }
}

impl Message<Answer> for Briefing {
    type Reply = Result<BriefingStep, String>;
    async fn handle(&mut self, m: Answer, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let r = self.engine.answer(m.0).await;
        self.after(ctx).await;
        r
    }
}

impl Message<Undo> for Briefing {
    type Reply = Result<BriefingStep, String>;
    async fn handle(&mut self, m: Undo, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let r = self.engine.undo(&m.id).await;
        self.after(ctx).await;
        r
    }
}

impl Message<Stop> for Briefing {
    type Reply = Result<BriefingState, String>;
    async fn handle(&mut self, m: Stop, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let r = self.engine.stop(&m.id).await;
        self.after(ctx).await;
        r
    }
}

impl Message<State> for Briefing {
    type Reply = Result<Option<BriefingState>, String>;
    async fn handle(&mut self, m: State, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(self.engine.state(m.id.as_ref()))
    }
}

impl Message<Heard> for Briefing {
    type Reply = Result<(), String>;
    async fn handle(&mut self, m: Heard, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let r = self.engine.heard(&m.id, m.seq);
        self.after(ctx).await;
        r
    }
}

impl Message<Log> for Briefing {
    type Reply = Result<Vec<BriefingLogRow>, String>;
    async fn handle(&mut self, m: Log, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.engine.log(&m.id).await
    }
}

impl Message<Tick> for Briefing {
    type Reply = ();
    async fn handle(&mut self, _: Tick, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.engine.tick().await;
        self.after(ctx).await;
    }
}

/// Declare wire contracts before starting producers, even when disabled.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use ::wire::RuntimeWire as _;
    rt.register_wire_event::<BriefingEvent>().await
}

/// The plugin: registers [`Briefing`] as [`BRIEFING_ACTOR`] when `briefing.enabled`, over the
/// live attention view and action paths, the decision model (keywords when not installed)
/// and the roster sqlite.
pub struct BriefingPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for BriefingPlugin {
    fn name(&self) -> &'static str {
        "briefing"
    }

    async fn declare_wire(&mut self, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let cfg: BriefingConfig = rt.section("briefing").unwrap_or_else(|e| {
            tracing::debug!("no [briefing] config section, using defaults: {e}");
            BriefingConfig::default()
        });
        if !cfg.enabled {
            tracing::info!("briefing disabled by config");
            return Ok(());
        }
        let store: Arc<dyn ports::BriefingStore> =
            match store::SqliteStore::open(&rt.data_dir.join(roster::DB)).await {
                Ok(s) => Arc::new(s),
                Err(e) => {
                    tracing::warn!(
                        "briefing: store unavailable, keeping briefings in memory: {e:#}"
                    );
                    Arc::new(ports::MemoryStore::default())
                }
            };
        let classifier = classify::WithFallback::open(rt);
        tracing::info!(classifier = %ports::AnswerClassifier::name(&classifier), "briefing ready");
        let deps = Deps {
            source: Arc::new(live::LiveSource),
            sink: Arc::new(live::LiveSink),
            clock: Arc::new(ports::SystemClock),
            classifier: Arc::new(classifier),
            // D8 polish (`briefing.polish`, off by default): the title-role side call, validated.
            polisher: cfg
                .polish
                .then(|| Arc::new(live::TitlePolisher::default()) as Arc<dyn ports::Polisher>),
            store,
        };
        let actor = Briefing::spawn(Briefing::new(cfg, deps, Some(rt.clone())));
        actor.register(BRIEFING_ACTOR)?;
        Ok(())
    }
}
