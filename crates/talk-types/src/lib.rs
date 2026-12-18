//! The talk's bus contract (design doc 76 §4.9): [`TalkEvent`] and the types it carries, split out
//! of `talk` (design doc 253 row 1.4) so crates that only hear the event (`meeting`) do not wait on
//! the talk body. `talk` re-exports every item here, so `talk::TalkEvent` and friends are unchanged.

use runtime::SessionId;
use serde::{Deserialize, Serialize};
use voice::mic::Aec;
use voice::{Sink, SpeechId};

/// One talk (start → stop). Time-ordered like [`SpeechId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct TalkId(pub uuid::Uuid);

impl TalkId {
    /// Time-ordered id.
    pub fn new() -> Self {
        Self(uuid::Uuid::now_v7())
    }
}

impl Default for TalkId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for TalkId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for TalkId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

/// The talk's state machine (76 §4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// No talk, or the one just started with nothing heard yet.
    Idle,
    /// The user may speak; the gate decides utterances, the turn policy commits.
    Listening,
    /// A turn was submitted; no audio yet.
    Thinking,
    /// 145 §0.2: a tool call of the turn runs; nothing queued or playing.
    Working,
    /// The agent is being heard.
    Speaking,
    /// Stage 1 of a barge-in: playback paused, queue kept, decision pending.
    Holding,
    /// Stage 2 committed: everything cut, the heard prefix kept.
    Interrupted,
}

/// Why a hold ended in playback resuming (76 §4.4 stage 2 a/b, and noise).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResumeReason {
    /// Every word of the candidate is in `talk.backchannels`.
    Backchannel,
    /// The candidate is a fuzzy prefix of what the agent just said.
    Echo,
    /// The gate opened on something that never became a word.
    Noise,
}

/// What a talk runs without (76 §0.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TalkDegradation {
    /// No echo cancellation on this host; headphones recommended.
    MicNoAec,
}

/// Why a talk ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum EndReason {
    /// `StopTalk`.
    Stopped,
    /// The frontend connection that started it closed.
    Disconnected,
    /// The session closed (`CloseTree`).
    SessionClosed,
    /// Devices, model or the session failed.
    Error {
        /// What went wrong.
        message: String,
    },
}

/// Bus events (76 §4.9); the RPC bridge forwards them to subscribers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type")]
pub enum TalkEvent {
    /// The lease is held and the devices are open.
    TalkStarted {
        /// Talk.
        id: TalkId,
        /// Its session.
        session: SessionId,
        /// Where speech goes.
        sink: Sink,
        /// Echo cancellation in effect.
        aec: Aec,
        /// Milliseconds since the talk started (0 here; the marker's clock).
        since_ms: u64,
    },
    /// Every transition of the state machine (76 §4.2).
    TalkState {
        /// Talk.
        id: TalkId,
        /// New state.
        state: State,
    },
    /// RMS per 20 ms of the last 160 ms of mic audio, 0.0–1.0, linear, oldest first.
    /// Named apart from `MeetingEvent::Level`: both ride the one UI event stream.
    TalkLevel {
        /// Talk.
        id: TalkId,
        /// Eight values, ~6 events/s.
        rms: [f32; 8],
    },
    /// Text of utterance `utterance` so far; `final: true` once, with the closed
    /// utterance's whole text. Partials are for the frontend only.
    Heard {
        /// Talk.
        id: TalkId,
        /// Utterance index within the talk.
        utterance: u32,
        /// Whole utterance so far.
        text: String,
        /// The gate closed this utterance; no more text for it.
        #[serde(rename = "final")]
        is_final: bool,
    },
    /// A sentence of the agent's started playing — the agent subtitle.
    Saying {
        /// Talk.
        id: TalkId,
        /// The sentence's utterance.
        speech: SpeechId,
        /// The sentence, spoken form.
        text: String,
    },
    /// The input the session received, marker included.
    Submitted {
        /// Talk.
        id: TalkId,
        /// `[spoken, N s] …` or `[spoken, N s, interrupted] …`.
        text: String,
        /// The previous turn was cut off by this one.
        interrupted: bool,
    },
    /// Stage 1: the gate has been open `barge_in_min_ms`; playback paused.
    Holding {
        /// Talk.
        id: TalkId,
        /// How far into the agent's speech the hold began.
        since_speech_ms: u64,
    },
    /// Stage 2 (a)/(b): playback resumed from the paused sample.
    Resumed {
        /// Talk.
        id: TalkId,
        /// Why.
        reason: ResumeReason,
    },
    /// Stage 2 (c): the five cuts committed (76 §4.5).
    Interrupted {
        /// Talk.
        id: TalkId,
        /// Sentences of the turn the user heard (kept in history).
        heard_sentences: u32,
        /// Sentences generated or queued but never heard (dropped).
        dropped_sentences: u32,
    },
    /// Remote sink: cut every buffered packet now.
    Flush {
        /// Talk.
        id: TalkId,
    },
    /// At start, on hosts without echo cancellation.
    Degraded {
        /// Talk.
        id: TalkId,
        /// What is missing.
        degradation: TalkDegradation,
    },
    /// The talk ended; devices closed, lease returned.
    TalkFinished {
        /// Talk.
        id: TalkId,
        /// Why.
        reason: EndReason,
    },
    /// 145 §0.6: a harness sentence the talk spoke (approval announce).
    Announced {
        /// Talk.
        id: TalkId,
        /// The sentence, spoken form.
        text: String,
    },
}

impl wire::WireEvent for TalkEvent {
    const TOPIC: &'static str = "talk.events";
}
