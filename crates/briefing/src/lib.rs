//! "Brief me" (design 248 §5, §6.3). Lane-2 stand-in written from the build contract (§2 wire
//! types, §3 actor messages) because lane 1's skeleton had not landed; lane 1's crate replaces
//! this file wholesale on merge. The actor answers every message with an error.

pub mod wire;

pub use wire::*;

use kameo::Actor;
use kameo::message::{Context, Message};

/// Registry name of the [`Briefing`] actor.
pub const BRIEFING_ACTOR: &str = "briefing";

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

/// `ask` → [`BriefingState`]: pause.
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

/// `ask` → `()`: the client finished playing utterance `seq`.
#[derive(Clone, Debug)]
pub struct Heard {
    /// The briefing.
    pub id: BriefingId,
    /// The utterance played.
    pub seq: u32,
}

/// The [`BRIEFING_ACTOR`] actor (stand-in).
#[derive(Actor, Default)]
pub struct Briefing;

const MISSING: &str = "briefing engine not built in this branch";

macro_rules! missing {
    ($($m:ty => $r:ty),* $(,)?) => {$(
        impl Message<$m> for Briefing {
            type Reply = Result<$r, String>;
            async fn handle(&mut self, _: $m, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
                Err(MISSING.into())
            }
        }
    )*};
}

missing! {
    Start => BriefingStep,
    Next => BriefingStep,
    Answer => BriefingStep,
    Undo => BriefingStep,
    Stop => BriefingState,
    State => Option<BriefingState>,
    Heard => (),
}
