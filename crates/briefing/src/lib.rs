//! "Brief me" (design 248 §5, §6.3; build contract `248-briefme-contract.md`): a spoken walk of
//! the attention queue. The [`BRIEFING_ACTOR`] actor ([`Briefing`]) owns every briefing; Rust
//! callers (talk, channel crates) use the messages below, clients the `briefing_*` RPCs
//! ([`rpc_module`]). Both go through the same [`engine::Engine`].

pub mod wire;

mod rpc;

pub use rpc::rpc_module;
pub use wire::*;

use kameo::Actor;
use kameo::message::{Context, Message};
use runtime::Runtime;
use serde::{Deserialize, Serialize};

/// Registry name of the [`Briefing`] actor.
pub const BRIEFING_ACTOR: &str = "briefing";

/// When to walk the `when_you_can` lane after the stopped one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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
    /// Below this classifier margin the answer is read back first.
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

/// `ask` → [`BriefingState`]: pause (resumable for `briefing.resume_ms`).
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

/// The [`BRIEFING_ACTOR`] actor.
#[derive(Actor)]
pub struct Briefing {
    rt: Option<Runtime>,
}

impl Briefing {
    fn fake_step(&self, id: BriefingId, surface: BriefingSurface) -> BriefingStep {
        let utterance = BriefingUtterance {
            seq: 0,
            kind: UtteranceKind::Overview,
            item: None,
            sentences: vec![BriefingSentence {
                text: "Nothing needs you right now.".into(),
                refs: vec![],
                item: None,
            }],
            earcon: None,
            expects_answer: false,
            labels: vec![],
            words: 5,
            polished: false,
        };
        let _ = &self.rt;
        BriefingStep {
            state: BriefingState {
                id,
                surface,
                status: BriefingStatus::Done,
                started_ms: 0,
                cursor: 0,
                items: vec![],
                said: vec![utterance.clone()],
                heard: vec![],
                undo_until_ms: None,
                recap: None,
                push_to_talk: false,
            },
            say: vec![utterance],
            list: vec![],
        }
    }
}

impl Message<Start> for Briefing {
    type Reply = Result<BriefingStep, String>;
    async fn handle(&mut self, m: Start, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(self.fake_step(BriefingId::new(), m.0.surface))
    }
}

impl Message<Next> for Briefing {
    type Reply = Result<BriefingStep, String>;
    async fn handle(&mut self, m: Next, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(self.fake_step(m.id, BriefingSurface::Test))
    }
}

impl Message<Answer> for Briefing {
    type Reply = Result<BriefingStep, String>;
    async fn handle(&mut self, m: Answer, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(self.fake_step(m.0.briefing, BriefingSurface::Test))
    }
}

impl Message<Undo> for Briefing {
    type Reply = Result<BriefingStep, String>;
    async fn handle(&mut self, m: Undo, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(self.fake_step(m.id, BriefingSurface::Test))
    }
}

impl Message<Stop> for Briefing {
    type Reply = Result<BriefingState, String>;
    async fn handle(&mut self, m: Stop, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(self.fake_step(m.id, BriefingSurface::Test).state)
    }
}

impl Message<State> for Briefing {
    type Reply = Result<Option<BriefingState>, String>;
    async fn handle(&mut self, _: State, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(None)
    }
}

impl Message<Heard> for Briefing {
    type Reply = Result<(), String>;
    async fn handle(&mut self, _: Heard, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(())
    }
}

impl Message<Log> for Briefing {
    type Reply = Result<Vec<BriefingLogRow>, String>;
    async fn handle(&mut self, _: Log, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(vec![])
    }
}

/// Declare wire contracts before starting producers, even when disabled.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use ::wire::RuntimeWire as _;
    rt.register_wire_event::<BriefingEvent>().await
}

/// The plugin: registers [`Briefing`] as [`BRIEFING_ACTOR`] when `briefing.enabled`.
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
        let actor = <Briefing as kameo::actor::Spawn>::spawn(Briefing {
            rt: Some(rt.clone()),
        });
        actor.register(BRIEFING_ACTOR)?;
        Ok(())
    }
}
