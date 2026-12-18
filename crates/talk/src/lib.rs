//! Talk (design doc 76): one live, interruptible spoken conversation between
//! the user and one session. Audio → `voice::live::Utterer` → the session as
//! `[spoken, N s]` text → committed blocks → sentences → Pocket TTS → speaker;
//! a barge-in is an explicit event that cuts playback, the queue and the model
//! turn at once and keeps only what the user heard (76 §0.6, §0.7).
//!
//! Public surface consumed by other plugins and the frontends:
//! - commands on the [`TALK_ACTOR`] actor ([`Talk`]): [`StartTalk`],
//!   [`PushAudio`], [`StopTalk`], [`TalkStatus`]
//! - events: [`TalkEvent`]
//! - config: [`TalkConfig`] (`talk:`)
//!
//! The types, the config and the RPC shape are the contract (76 §4.1,
//! §4.9–§4.11, §5.1, §6); the behaviour is [`Talk`] over the pure
//! [`policy::Policy`]: the actor owns the devices, the lease, the timers and
//! the bus, and does exactly what the policy tells it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use agent::AgentEvent;
use briefing::{
    AnswerSource, BriefingAnswer, BriefingEvent, BriefingEventKind, BriefingId, BriefingStart,
    BriefingStatus, BriefingStep, BriefingSurface,
};
use kameo::actor::{ActorRef, Spawn as _};
use kameo::message::{Context, Message};
use runtime::{Runtime, SessionId};
use serde::{Deserialize, Serialize};
use tools::{CloseAck, CloseTree, RegisterLifecycle};
use voice::live::Utterer;
use voice::mic::{Capture, Chunk};
use voice::{ModelState, SpeechId, VoiceEvent};

use policy::{Action, Input, Policy, Timer};

/// Hub RPC methods and typed clients.
pub mod rpc_hub;

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([rpc::rpc_module(server.clone()), rpc_hub::rpc_module(server)])
        .expect("talk RPC composition")
}

/// Call-me `open_with` need resolution and spoken ask/approval routing.
pub mod open_with;
mod policy;
/// `session_speak_last` read-aloud RPC helpers.
pub mod speak_last;
pub use open_with::TalkOpenWith;
pub use speak_last::{SpeakLastReply, SpeakLastTurn};
/// Speech, dictation and live-conversation RPC methods.
pub mod rpc;
pub use rpc::SpeechApiClient;
/// 248 responder mode: a briefing answers the talk's turns.
pub mod responder;
pub use responder::{BriefingPort, TalkResponder};
pub mod rpc_support;

/// Registry name of the [`Talk`] actor.
pub const TALK_ACTOR: &str = "talk";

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

/// Where the agent's speech goes and where audio comes from (76 §0.3):
/// `voice`'s type, so a talk and a `Speak` name the same sink. Wire:
/// `"client" | "device"`.
pub use voice::Sink;
/// Echo cancellation the talk runs with (76 §0.5): reported, not chosen.
/// Wire: `"vpio" | "none"`.
pub use voice::mic::Aec;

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

/// What stage 1 of a barge-in does to the player (76 §4.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Hold {
    /// Pause playback while the classifier decides (default).
    Pause,
    /// Keep speaking until the decision — for measurement, not a preference.
    None,
}

/// Which echo cancellation to ask the mic for (76 §4.10 `talk.aec`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AecMode {
    /// VoiceProcessingIO where it exists, plain mic with [`TalkDegradation::MicNoAec`] elsewhere.
    Prefer,
    /// Plain mic even on macOS; for measurements.
    Off,
}

/// End-of-turn model (76 §0.8, §10 step 10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TurnModel {
    /// The silence + punctuation rule only.
    None,
    /// Smart Turn v3 on ONNX Runtime; refused until `<data_dir>/models/smart-turn` exists.
    SmartTurn,
}

/// `talk:` config section (76 §4.10).
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TalkConfig {
    /// `false`: no actor, `talk_*` RPC answers "talk is disabled".
    pub enabled: bool,
    /// Stage 1: the gate must stay open this long before playback pauses.
    pub barge_in_min_ms: u64,
    /// Stage 2 fallback: onset → decision deadline when no partial has arrived
    /// (76 §4.4 says 900; raise it where the STT window lands later, e.g. debug builds).
    pub decide_ms: u64,
    /// VAD probability a frame must exceed to count as speech while the agent
    /// speaks (`Speaking`/`Holding`); `Listening`/`Thinking` keep the gate's 0.5.
    pub barge_in_vad: f32,
    /// The turn commits this long after an utterance closes without terminal punctuation.
    pub end_of_turn_ms: u64,
    /// The same, when the utterance ends in `.`, `?` or `!`.
    pub end_of_turn_punct_ms: u64,
    /// Whether stage 1 pauses the player.
    pub hold: Hold,
    /// Words that, alone, are an acknowledgement rather than a cut-in; lowercase, no punctuation.
    pub backchannels: Vec<String>,
    /// Levenshtein ratio at or above which a candidate that prefixes the last two
    /// seconds of the agent's speech is treated as echo.
    pub echo_ratio: f32,
    /// Echo cancellation to ask the mic for.
    pub aec: AecMode,
    /// End-of-turn model.
    pub turn_model: TurnModel,
    /// 145 §0.4: inline tool calls promote to a job after this long; 0 = never.
    pub promote_after_ms: u64,
}

impl Default for TalkConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            barge_in_min_ms: 400,
            decide_ms: 900,
            barge_in_vad: 0.7,
            end_of_turn_ms: 700,
            end_of_turn_punct_ms: 250,
            hold: Hold::Pause,
            backchannels: [
                "yeah", "yep", "yes", "mhm", "mm", "mm-hmm", "uh-huh", "ok", "okay", "right",
                "sure", "hm", "hmm", "i see", "got it",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            echo_ratio: 0.8,
            aec: AecMode::Prefer,
            turn_model: TurnModel::None,
            promote_after_ms: 5000,
        }
    }
}

/// Start a talk on `session` (76 §4.1). One per daemon: a second answers
/// `"already talking"`. `sample_rate` is the remote client's PCM rate
/// ([`Sink::Client`] only); `None` = the daemon's microphone.
/// `ask` → `Result<TalkId, String>`.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct StartTalk {
    /// The session the conversation is with.
    pub session: SessionId,
    /// Where speech goes and where audio comes from.
    pub sink: Sink,
    /// Rate of the PCM the client will push; a multiple of 50 (20 ms chunks).
    pub sample_rate: Option<u32>,
    /// Optional opening behaviour (e.g. speak a pending `needs_you` question/approval first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_with: Option<TalkOpenWith>,
    /// 248: a briefing answers the turns instead of the session (contract §7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder: Option<TalkResponder>,
}

/// Switch talk `id` to responder mode (`Some`) or back to its session (`None`, which also
/// pauses the briefing so "brief me" resumes it). Attaching speaks every utterance of the
/// briefing after its last answer. `ask` → `Result<(), String>`.
#[derive(Clone, Debug)]
pub struct SetResponder {
    /// The talk.
    pub id: TalkId,
    /// The responder, or `None` for the session.
    pub responder: Option<TalkResponder>,
}

/// Push-to-talk (248 §5.7): the voice key went down (`true`) or up. While a briefing runs on a
/// talk without echo cancellation, the mic is heard only while the key is down.
/// `ask` → `Result<(), String>`.
#[derive(Clone, Copy, Debug)]
pub struct PushToTalk {
    /// The talk.
    pub id: TalkId,
    /// Key held.
    pub down: bool,
}

/// The remote leg (76 §5.3): mono i16 PCM at the rate given at start, any
/// length, and the highest `SpeechAudio.seq` whose playback ended on the
/// client — the heard-prefix ledger's position for [`Sink::Client`].
/// `ask` → `Result<(), String>`.
#[derive(Clone, Debug)]
pub struct PushAudio {
    /// The talk the audio belongs to.
    pub id: TalkId,
    /// The samples.
    pub pcm: Vec<i16>,
    /// Highest `seq` of the utterance the client has finished playing.
    pub played_seq: Option<u32>,
    /// Utterance `played_seq` belongs to (`None` = current utterance, for older clients).
    pub played_speech: Option<SpeechId>,
}

/// Stop `id`: stops speech, ends the audio task, returns the engine lease.
/// Idempotent. `ask` → `Result<(), String>`.
#[derive(Clone, Copy, Debug)]
pub struct StopTalk {
    /// The talk to stop.
    pub id: TalkId,
}

/// How long a `Sink::Client` talk survives after its owning connection closes
/// so mobile network handoffs (Wi-Fi ↔ 5G while locked) can call [`ReattachTalk`].
pub const RECONNECT_GRACE: Duration = Duration::from_secs(15);

/// Bind the connection that started `id` so disconnect cleanup (immediate for
/// [`Sink::Device`], [`RECONNECT_GRACE`] for [`Sink::Client`]) tracks it.
/// `ask` → `Result<(), String>`.
#[derive(Clone, Debug)]
pub struct BindPeer {
    /// The talk to bind.
    pub id: TalkId,
    /// The owning connection.
    pub peer: rpc_core::RpcPeer,
}

/// Rebind an active [`Sink::Client`] talk to `peer`, cancelling any pending
/// disconnect grace timer. Idempotent when `peer` already owns `id`.
/// `ask` → `Result<Active, String>`.
#[derive(Clone, Debug)]
pub struct ReattachTalk {
    /// The talk to reattach.
    pub id: TalkId,
    /// The new (or current) owning connection.
    pub peer: rpc_core::RpcPeer,
}

/// The running talk and the streaming model's state. `ask` → [`TalkState`].
#[derive(Clone, Copy, Debug)]
pub struct TalkStatus;

/// The one live talk, as [`TalkStatus`] reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Active {
    /// The talk.
    pub id: TalkId,
    /// Its session.
    pub session: SessionId,
    /// Where the state machine is.
    pub state: State,
    /// Echo cancellation it runs with.
    pub aec: Aec,
}

/// Reply to [`TalkStatus`].
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TalkState {
    /// The talk running, if any (one per daemon).
    pub active: Option<Active>,
    /// The streaming STT model's lifecycle (the `Utterer` the talk leases).
    pub model: ModelState,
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

/// Declare wire contracts before starting producers, even when disabled.
pub async fn declare_wire(rt: &runtime::Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<TalkEvent>().await
}

/// Prompt block registered as `RegisterPrompt { plugin: "talk" }` (76 §0.11).
const PROMPT: &str = "## Live talk\n\
You are talking out loud. Your reply is synthesised to speech and played on the user's speaker \
the moment you write it, so the user and anyone with them hears you aloud, in the room. When the \
user asks you to say something to a person present (\"say hello to my friend\"), just say it in \
your reply — they are listening. Do not send messages, DM, or look up agents or contacts for \
people the user mentions unless they explicitly ask you to send a message elsewhere; you are a \
voice in the room, not a messenger.\n\
A user message that starts with `[spoken, N s]` was said aloud to you just now, in a live \
conversation: what follows is a transcript of N seconds of speech, so read through recognition \
slips and never quote them back. Your reply is spoken to the user sentence by sentence as you \
write it. Write for the ear: short spoken sentences, short paragraphs, the answer first. No \
markdown, lists, headings, tables, code blocks, URLs or file paths; say names the way you would \
say them aloud. Before a batch of tool calls say one short sentence about what you are about to \
do — that sentence is what the user hears while the tools run, and their chance to stop you. \
Each set_status line is spoken aloud too, the moment you set it: write it as plain spoken words, \
and do not say the same thing again in your reply. \
The user can cut you off at any time. When that happens, your history keeps only the sentences \
they actually heard — your own message is truncated to them — and the next user message starts \
with `[spoken, N s, interrupted]`; carry on from what they heard, do not repeat the rest. Keep \
this spoken style while the messages carry the `[spoken …]` marker.\n\
Aloud, one or two sentences; if there is more, say the rest is on screen. Never say tag names or \
tool identifiers aloud — no angle-bracket tags, no snake_case names; say what happened in plain \
words. A result that arrives while you talk (a job result, a reminder, a message from another \
agent) gets one sentence aloud and an offer of the detail; several results in one message get one \
sentence for all of them. A tool result that says it was promoted to a job means the work goes on \
in the background: say one short sentence such as \"I'll tell you when it's done\", then stop — \
never wait for it or poll. Progress on running work is visual; speak it only when it matters, at \
most one sentence per minute per job — silence is fine. A remark that arrives while you are \
working joins the running turn: acknowledge it in one clause and continue, unless it tells you to \
stop.";

/// Chunks per [`TalkEvent::TalkLevel`] (160 ms).
const LEVELS: usize = 8;
/// How long the audio task waits for a chunk before rechecking cancel.
const POLL: Duration = Duration::from_millis(50);

/// The one talk (76 §4.1).
struct Live {
    id: TalkId,
    session: SessionId,
    sink: Sink,
    aec: Aec,
    policy: Policy,
    /// Ends the audio task.
    cancel: Arc<AtomicBool>,
    /// The gate's speech threshold (`f32` bits), read by the task each chunk.
    vad_threshold: Arc<AtomicU32>,
    /// The remote PCM inbox ([`Sink::Client`]).
    remote: Option<Remote>,
    /// Generation per [`Timer`]; a stale [`Fired`] is dropped.
    timers: [u64; 4],
    /// `Voice::Pause` is in effect.
    paused: bool,
    /// Stop requested; `TalkFinished` follows when the task hands the engine back.
    ending: Option<EndReason>,
    /// The last `TurnStarted`, for the first-sentence latency log (76 §4.8).
    turn_started: Option<Instant>,
    /// Tool calls of the live session's turn still running (145 §0.2).
    tools: u32,
    /// Monotonic peer-binding generation; stale `PeerClosed` messages are ignored.
    owner_gen: u64,
    /// Currently attached `RpcPeer::id()`, for idempotent `ReattachTalk`.
    owner_peer: Option<u64>,
    /// Monotonic grace-timer generation; cancelled by bumping on reattach/end.
    grace_gen: u64,
    /// `true` while waiting for `ReattachTalk` after a `Sink::Client` peer closed.
    in_grace: bool,
    pending_need: Option<open_with::PendingNeed>,
    /// 248: the briefing answering the turns, if any.
    responder: Option<responder::Responder>,
    /// 248: the briefing this talk left paused; its `Resumed` on this talk's surface (Brief me
    /// or resume on a screen, the headset) re-attaches the talk.
    paused_briefing: Option<BriefingId>,
    /// 248 §5.7: the voice key and the utterance it let through.
    ptt: Ptt,
}

/// Push-to-talk gate state.
#[derive(Clone, Copy, Debug, Default)]
struct Ptt {
    /// The voice key is held.
    down: bool,
    /// An onset passed while it was held; its text and close pass too.
    open: bool,
    /// The last utterance whose text passed (a final may land after `Close`).
    utterance: Option<u32>,
}

impl Live {
    /// No echo cancellation on the device mic (`Degraded { mic_no_aec }`).
    fn no_aec(&self) -> bool {
        self.sink == Sink::Device && self.aec == Aec::None
    }

    /// Whether the audio task's report reaches the policy: always, unless a push-to-talk
    /// briefing runs and the voice key is up.
    fn ptt_pass(&mut self, progress: &Progress) -> bool {
        if !self.responder.as_ref().is_some_and(|r| r.push_to_talk) {
            return true;
        }
        let g = &mut self.ptt;
        match progress {
            Progress::Onset => {
                g.open = g.down;
                g.open
            }
            Progress::Text { utterance, .. } => {
                let pass = g.open || g.utterance == Some(*utterance);
                if pass {
                    g.utterance = Some(*utterance);
                }
                pass
            }
            Progress::Close => std::mem::take(&mut g.open),
            Progress::Level(_) | Progress::Finished { .. } => true,
        }
    }

    /// Leave responder mode; a paused briefing is remembered for its `Resumed`.
    fn leave_briefing(&mut self) {
        if let Some(r) = self.responder.take() {
            self.paused_briefing = (r.status == BriefingStatus::Paused).then_some(r.id);
        }
        self.ptt = Ptt::default();
    }
}

/// The briefing surface a talk on `sink` speaks for: the device is the desktop; a client sink is
/// the phone's call.
fn briefing_surface(sink: Sink) -> BriefingSurface {
    if sink == Sink::Device {
        BriefingSurface::Desktop
    } else {
        BriefingSurface::Phone
    }
}

/// The actor's end of a client talk's audio: pushed PCM rechunked into 20 ms
/// chunks for the task (the dictation shape).
struct Remote {
    tx: Sender<Chunk>,
    pending: Vec<f32>,
    /// Samples per chunk: `sample_rate / 50`.
    chunk: usize,
}

/// What the audio task tells the actor.
enum Progress {
    /// The gate opened.
    Onset,
    /// The gate closed.
    Close,
    /// A text piece.
    Text {
        utterance: u32,
        text: String,
        is_final: bool,
    },
    /// RMS per chunk of the last 160 ms.
    Level([f32; LEVELS]),
    /// The task ended. `None` engine: lost to a model failure.
    Finished {
        reason: EndReason,
        engine: Box<Option<Utterer>>,
    },
}

/// `tell` to the actor from the task.
struct Report {
    id: TalkId,
    progress: Progress,
}

/// `tell` from a timer task.
struct Fired {
    id: TalkId,
    timer: Timer,
    generation: u64,
}

/// `tell` from a peer-close watcher task.
struct PeerClosed {
    id: TalkId,
    generation: u64,
}

/// `tell` from a `Sink::Client` disconnect-grace timer task.
struct GraceExpired {
    id: TalkId,
    generation: u64,
}

fn slot(t: Timer) -> usize {
    match t {
        Timer::EndOfTurn => 0,
        Timer::Hold => 1,
        Timer::Decide => 2,
        Timer::PlaybackTimeout => 3,
    }
}

fn voice() -> Option<ActorRef<voice::Voice>> {
    ActorRef::lookup(voice::VOICE_ACTOR).ok().flatten()
}

fn dictation() -> Option<ActorRef<voice::Dictation>> {
    ActorRef::lookup(voice::DICTATION_ACTOR).ok().flatten()
}

fn agents() -> Option<ActorRef<agent::Agents>> {
    ActorRef::lookup(agent::AGENT_ACTOR).ok().flatten()
}

fn tools_ask() -> Option<ActorRef<tools::AskUser>> {
    ActorRef::lookup(tools::ASK_ACTOR).ok().flatten()
}

fn tools_approval() -> Option<ActorRef<tools::Approval>> {
    ActorRef::lookup(tools::APPROVAL_ACTOR).ok().flatten()
}

/// Responder mode: speak a briefing step's `say` — asking `Next` while it is empty and the
/// briefing runs (bounded) — and keep the responder's status. A failed call ends responder
/// mode with one sentence; the talk is the session's again.
async fn respond(
    port: &dyn BriefingPort,
    live: &mut Live,
    mut step: Result<BriefingStep, String>,
) -> Vec<Action> {
    let mut out = Vec::new();
    for _ in 0..4 {
        let s = match step {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("talk: briefing: {e}");
                live.responder = None;
                live.paused_briefing = None;
                live.ptt = Ptt::default();
                out.extend(live.policy.step(
                    Input::Announce("The briefing is not available right now.".into()),
                    Instant::now(),
                ));
                return out;
            }
        };
        let push = s.state.push_to_talk || live.no_aec();
        let r = live
            .responder
            .get_or_insert_with(|| responder::Responder::new(s.state.id.clone(), push));
        r.id = s.state.id.clone();
        r.status = s.state.status;
        r.push_to_talk = push;
        out.extend(r.say(&mut live.policy, &s.say, Instant::now()));
        r.seen(&s.state);
        live.paused_briefing = None;
        if !s.say.is_empty() || r.status != BriefingStatus::Running {
            break;
        }
        step = port.next(&r.id).await;
    }
    if live.responder.as_ref().is_some_and(|r| r.finished()) {
        live.leave_briefing();
    }
    out
}

/// The [`TALK_ACTOR`] actor: owns the one talk (76 §4.1) — its lease, its
/// devices, its timers — and carries out the [`Policy`]'s decisions.
#[derive(kameo::Actor)]
pub struct Talk {
    rt: Runtime,
    cfg: TalkConfig,
    active: Option<Live>,
    reconnect_grace: Duration,
    live_tx: tokio::sync::watch::Sender<Option<Active>>,
    /// 248: the briefing engine responder mode talks to.
    port: Arc<dyn BriefingPort>,
}

impl Drop for Talk {
    fn drop(&mut self) {
        let _ = self.live_tx.send(None);
    }
}

impl Talk {
    /// No talk running.
    pub fn new(rt: Runtime, cfg: TalkConfig) -> Self {
        let (live_tx, _) = tokio::sync::watch::channel(None);
        Self {
            rt,
            cfg,
            active: None,
            reconnect_grace: RECONNECT_GRACE,
            live_tx,
            port: responder::actor_port(),
        }
    }

    fn live_snapshot(&self) -> Option<Active> {
        self.active
            .as_ref()
            .filter(|l| l.ending.is_none())
            .map(|l| Active {
                id: l.id,
                session: l.session,
                state: l.policy.state,
                aec: l.aec,
            })
    }

    fn sync_live(&self) {
        let next = self.live_snapshot();
        self.live_tx.send_if_modified(|cur| {
            if *cur == next {
                false
            } else {
                *cur = next;
                true
            }
        });
    }

    /// Feed the policy one input and do what it says.
    async fn step(&mut self, me: &ActorRef<Self>, input: Input) {
        let now = Instant::now();
        let Some(live) = self.active.as_mut() else {
            return;
        };
        let actions = live.policy.step(input, now);
        self.sync_live();
        self.run(me, actions).await;
        self.tick(me).await;
    }

    /// Responder mode, after every input: tell the briefing which utterances were heard,
    /// ask `Next` when it is idle, and hand the talk back to its session once the briefing
    /// paused or ended and nothing of it is left to hear. Bounded: an unplayable `Next`
    /// (TTS down) cannot loop.
    async fn tick(&mut self, me: &ActorRef<Self>) {
        let port = self.port.clone();
        for _ in 0..8 {
            let Some(live) = self.active.as_mut().filter(|l| l.ending.is_none()) else {
                return;
            };
            let Some(r) = live.responder.as_mut() else {
                return;
            };
            let settled = r.settle(&live.policy);
            let id = r.id.clone();
            if r.finished() {
                tracing::info!(target: "talk", briefing = %id, "briefing over; talk back to its session");
                live.leave_briefing();
            }
            for seq in settled.heard {
                if let Err(e) = port.heard(&id, seq).await {
                    tracing::warn!(briefing = %id, seq, "talk: briefing heard: {e}");
                }
            }
            if !settled.idle || live.responder.is_none() {
                return;
            }
            let step = port.next(&id).await;
            let actions = respond(&*port, live, step).await;
            self.sync_live();
            self.run(me, actions).await;
        }
    }

    /// Switch the live talk to `briefing` (contract §7): speak what it said since its last
    /// answer, then answer every turn through it.
    async fn attach(&mut self, me: &ActorRef<Self>, briefing: String) -> Result<(), String> {
        let port = self.port.clone();
        let id = BriefingId(briefing);
        let state = port
            .state(&id)
            .await?
            .ok_or_else(|| format!("no briefing {id}"))?;
        if matches!(state.status, BriefingStatus::Done | BriefingStatus::Paused) {
            return Err(format!("briefing {id} is not running"));
        }
        let Some(live) = self.active.as_mut().filter(|l| l.ending.is_none()) else {
            return Err("not talking".into());
        };
        let mut r = responder::Responder::new(id, state.push_to_talk || live.no_aec());
        r.status = state.status;
        let actions = r.say(
            &mut live.policy,
            &responder::unanswered(&state),
            Instant::now(),
        );
        r.seen(&state);
        live.responder = Some(r);
        live.paused_briefing = None;
        live.ptt = Ptt::default();
        self.sync_live();
        self.run(me, actions).await;
        self.tick(me).await;
        Ok(())
    }

    /// 248: the briefing moved without this talk (a chip, skip, undo, read-back yes/no or pause
    /// on the desktop panel or the phone sheet, another client): catch up from its state — cut
    /// what is stale, speak what is new, follow a pause — as if the answer had been spoken here.
    async fn follow(&mut self, me: &ActorRef<Self>) {
        let port = self.port.clone();
        let Some(id) = self
            .active
            .as_ref()
            .and_then(|l| l.responder.as_ref())
            .map(|r| r.id.clone())
        else {
            return;
        };
        let state = match port.state(&id).await {
            Ok(Some(s)) => s,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(briefing = %id, "talk: briefing state: {e}");
                return;
            }
        };
        let Some(Live {
            policy, responder, ..
        }) = self.active.as_mut().filter(|l| l.ending.is_none())
        else {
            return;
        };
        let Some(r) = responder.as_mut().filter(|r| r.id == id) else {
            return;
        };
        let now = Instant::now();
        let f = r.follow(&state);
        let mut actions = if f.hush {
            responder::hush(policy, Some(&mut *r), now)
        } else {
            Vec::new()
        };
        actions.extend(r.say(policy, &f.say, now));
        self.sync_live();
        self.run(me, actions).await;
        self.tick(me).await;
    }

    /// Resolve a `StartTalk.open_with` payload against pending asks/approvals and speak it first.
    async fn open_with_need(
        &mut self,
        me: &ActorRef<Self>,
        session: SessionId,
        open_with: TalkOpenWith,
    ) {
        let TalkOpenWith::NeedsYou { attention } = open_with;
        let asks = match tools_ask() {
            Some(a) => a.ask(tools::PendingAsks).await.unwrap_or_default(),
            None => Vec::new(),
        };
        let approvals = match tools_approval() {
            Some(a) => a.ask(tools::PendingApprovals).await.unwrap_or_default(),
            None => Vec::new(),
        };
        let need = open_with::resolve_need(&attention, session, &asks, &approvals);
        self.apply_open_with(me, need).await;
    }

    async fn apply_open_with(&mut self, me: &ActorRef<Self>, need: open_with::PendingNeed) {
        let prompt = open_with::opening_prompt(&need);
        if let Some(live) = self.active.as_mut() {
            live.pending_need = Some(need);
        }
        self.step(me, Input::Announce(prompt)).await;
    }

    /// Carry out `actions` in order (76 §4.5: one handler, nothing else between them).
    async fn run(&mut self, me: &ActorRef<Self>, actions: Vec<Action>) {
        let mut queue: std::collections::VecDeque<Action> = actions.into();
        while let Some(action) = queue.pop_front() {
            let Some(live) = self.active.as_mut() else {
                return;
            };
            let (id, session, sink) = (live.id, live.session, live.sink);
            // `RUST_LOG=talk=debug`: the state machine's every decision, the five cuts in order.
            tracing::debug!(?action, "talk");
            match action {
                Action::State(state) => self.rt.publish(TalkEvent::TalkState { id, state }).await,
                Action::Heard {
                    utterance,
                    text,
                    is_final,
                } => {
                    self.rt
                        .publish(TalkEvent::Heard {
                            id,
                            utterance,
                            text,
                            is_final,
                        })
                        .await;
                }
                Action::Speak { index, text } => {
                    if index == 0
                        && let Some(t) = live.turn_started
                    {
                        tracing::info!(target: "talk", "talk: first sentence spoken after {} ms (turn started → first Speak)", t.elapsed().as_millis());
                    }
                    let spoke = match voice() {
                        Some(v) => v
                            .ask(voice::Speak {
                                session,
                                text,
                                queue: true,
                                sink,
                            })
                            .await
                            .map_err(|e| e.to_string()),
                        None => Err("voice is disabled".into()),
                    };
                    match spoke {
                        Ok(speech) => live.policy.spoken(index, speech),
                        Err(e) => {
                            tracing::warn!("talk: speak failed: {e}");
                            let more = live.policy.failed(index);
                            queue.extend(more);
                        }
                    }
                }
                Action::Saying { speech, text } => {
                    if let (Some(t), Some(first)) =
                        (live.turn_started, live.policy.ledger.sentences.first())
                        && first.speech == Some(speech)
                    {
                        tracing::info!(target: "talk", "talk: first audio after {} ms", t.elapsed().as_millis());
                    }
                    self.rt
                        .publish(TalkEvent::Saying { id, speech, text })
                        .await;
                }
                Action::Submit { text, interrupted } => {
                    // 248 contract §7: in responder mode the briefing answers the turn; "brief me"
                    // in any talk switches it there.
                    let brief_me = live.responder.is_none() && responder::is_brief_me(&text);
                    if live.responder.is_some() || brief_me {
                        self.rt
                            .publish(TalkEvent::Submitted {
                                id,
                                text: text.clone(),
                                interrupted,
                            })
                            .await;
                        let now = Instant::now();
                        queue.extend(
                            live.policy
                                .step(Input::TurnFinished("briefing".into()), now),
                        );
                        let port = self.port.clone();
                        let no_aec = live.no_aec();
                        let step = match live.responder.as_mut() {
                            None => {
                                let start = BriefingStart {
                                    surface: briefing_surface(sink),
                                    resume: true,
                                    skip_overview: None,
                                    aec: Some(!no_aec),
                                    talk: Some(id.to_string()),
                                };
                                port.start(start).await
                            }
                            Some(r) => {
                                r.cut();
                                let transcript = responder::strip_marker(&text).to_owned();
                                let stop = responder::is_stop(&transcript);
                                let briefing = r.id.clone();
                                let answer = BriefingAnswer {
                                    briefing: briefing.clone(),
                                    transcript,
                                    source: AnswerSource::Voice,
                                    item: None,
                                    label: None,
                                };
                                let mut step = port.answer(answer).await;
                                // "stop" always hands the talk back, whatever the briefing heard.
                                if stop
                                    && let Ok(s) = step.as_mut()
                                    && s.state.status == BriefingStatus::Running
                                {
                                    match port.stop(&briefing).await {
                                        Ok(state) => s.state = state,
                                        Err(e) => {
                                            tracing::warn!(%briefing, "talk: briefing stop: {e}");
                                            s.state.status = BriefingStatus::Paused;
                                        }
                                    }
                                }
                                step
                            }
                        };
                        queue.extend(respond(&*port, live, step).await);
                        continue;
                    }
                    let route = if live.pending_need.is_some() {
                        Some(open_with::route_spoken_answer(
                            &mut live.pending_need,
                            &text,
                        ))
                    } else {
                        None
                    };
                    if let Some(route) = route {
                        match route {
                            open_with::SpokenRoute::AnswerAsk {
                                id: ask_id,
                                answers,
                            } => match agent::answer_ask(ask_id, Some(answers)).await {
                                Ok(_) => {
                                    self.rt
                                        .publish(TalkEvent::Submitted {
                                            id,
                                            text,
                                            interrupted,
                                        })
                                        .await;
                                    continue;
                                }
                                Err(e) => {
                                    tracing::warn!(%session, "talk open_with answer_ask failed: {e}");
                                }
                            },
                            open_with::SpokenRoute::ConfirmApproval { prompt } => {
                                self.rt
                                    .publish(TalkEvent::Submitted {
                                        id,
                                        text,
                                        interrupted,
                                    })
                                    .await;
                                let now = Instant::now();
                                queue.extend(
                                    live.policy.step(Input::TurnFinished("confirm".into()), now),
                                );
                                queue.extend(live.policy.step(Input::Announce(prompt), now));
                                continue;
                            }
                            open_with::SpokenRoute::ResolveApproval {
                                id: app_id,
                                decision,
                                announcement,
                            } => {
                                let resolved = match tools_approval() {
                                    Some(a) => a
                                        .ask(tools::Resolve {
                                            id: app_id,
                                            decision,
                                        })
                                        .await
                                        .unwrap_or(false),
                                    None => false,
                                };
                                if resolved {
                                    self.rt
                                        .publish(TalkEvent::Submitted {
                                            id,
                                            text,
                                            interrupted,
                                        })
                                        .await;
                                    queue.extend(
                                        live.policy
                                            .step(Input::Announce(announcement), Instant::now()),
                                    );
                                    continue;
                                }
                                tracing::warn!(
                                    %session,
                                    approval = %app_id.0,
                                    "talk open_with approval no longer pending; forwarding as message"
                                );
                            }
                            open_with::SpokenRoute::ForwardAsMessage => {}
                        }
                    }
                    let sent = match agents() {
                        Some(a) => a
                            .ask(agent::OwnerSendInput(agent::SendInput {
                                session: Some(session),
                                text: text.clone(),
                                files: Vec::new(),
                                delivery: agent::Delivery::NextTurn,
                                id: None,
                                channel: None,
                                origin: Some(agent::InputOrigin::User),
                            }))
                            .await
                            .map(|_| ())
                            .map_err(|e| e.to_string()),
                        None => Err("agent is not running".into()),
                    };
                    match sent {
                        Ok(()) => {
                            self.rt
                                .publish(TalkEvent::Submitted {
                                    id,
                                    text,
                                    interrupted,
                                })
                                .await;
                        }
                        Err(e) => {
                            tracing::warn!("talk: send_input failed: {e}");
                            // Nothing will answer: back to listening.
                            let more = live
                                .policy
                                .step(Input::TurnFinished("error".into()), Instant::now());
                            queue.extend(more);
                        }
                    }
                }
                Action::Cancel(keep) => {
                    if let Some(a) = agents() {
                        let _ = a
                            .ask(agent::Cancel {
                                session,
                                keep,
                                scope: agent::CancelScope::Root,
                                reason: agent::CancelReason::default(),
                                hold_queue: false,
                            })
                            .await;
                    }
                }
                Action::Trim { turn, keep } => {
                    if let Some(a) = agents()
                        && let Err(e) = a
                            .ask(agent::TrimAssistant {
                                session,
                                turn,
                                keep,
                            })
                            .await
                    {
                        tracing::warn!(%session, turn, "trim assistant: {e}");
                    }
                }
                Action::StopSpeech => {
                    if sink == Sink::Client {
                        self.rt.publish(TalkEvent::Flush { id }).await;
                    }
                    if let Some(v) = voice() {
                        let _ = v.ask(voice::Stop { id: None }).await;
                    }
                    live.paused = false;
                }
                Action::Pause => {
                    if let Some(v) = voice()
                        && let Ok(played) = v.ask(voice::Pause).await
                    {
                        live.policy.paused(played);
                        live.paused = true;
                    }
                }
                Action::Resume { reason, text } => {
                    if live.paused
                        && let Some(v) = voice()
                    {
                        let _ = v.ask(voice::Resume).await;
                    }
                    live.paused = false;
                    tracing::info!(target: "talk", ?reason, text = text.as_deref().unwrap_or(""), "resumed");
                    self.rt.publish(TalkEvent::Resumed { id, reason }).await;
                }
                Action::Holding { since_speech_ms } => {
                    tracing::info!(target: "talk", since_speech_ms, "holding");
                    self.rt
                        .publish(TalkEvent::Holding {
                            id,
                            since_speech_ms,
                        })
                        .await;
                }
                Action::Commit => {
                    // Where the player is, unless the hold's pause already said.
                    let played = match (sink, live.paused, voice()) {
                        (Sink::Device, false, Some(v)) => v.ask(voice::Position).await.ok(),
                        _ => None,
                    };
                    let cuts = live.policy.commit(played);
                    for a in cuts.into_iter().rev() {
                        queue.push_front(a);
                    }
                }
                Action::Interrupted {
                    heard,
                    dropped,
                    text,
                } => {
                    tracing::info!(target: "talk", heard, dropped, text = text.as_deref().unwrap_or(""), "interrupted");
                    self.rt
                        .publish(TalkEvent::Interrupted {
                            id,
                            heard_sentences: heard,
                            dropped_sentences: dropped,
                        })
                        .await;
                }
                Action::VadThreshold(t) => live.vad_threshold.store(t.to_bits(), Ordering::Relaxed),
                Action::Timer(timer, after) => {
                    let g = &mut live.timers[slot(timer)];
                    *g += 1;
                    if let Some(after) = after {
                        let (me, generation) = (me.clone(), *g);
                        tokio::spawn(async move {
                            tokio::time::sleep(after).await;
                            let _ = me
                                .tell(Fired {
                                    id,
                                    timer,
                                    generation,
                                })
                                .await;
                        });
                    }
                }
                Action::Steer(text) => {
                    let sent = match agents() {
                        Some(a) => a
                            .ask(agent::OwnerSteer(agent::Steer {
                                session,
                                id: runtime::InputId::new(),
                                text,
                                files: Vec::new(),
                                delivery: agent::Delivery::Steer,
                                channel: None,
                                origin: Some(agent::InputOrigin::User),
                            }))
                            .await
                            .map_err(|e| e.to_string()),
                        None => Err("agent is not running".into()),
                    };
                    if let Err(e) = sent {
                        tracing::warn!("talk: steer failed: {e}");
                    }
                }
                Action::Window(open) => self.set_talk(session, Some(open)).await,
                Action::Announced(text) => {
                    tracing::info!(target: "talk", %text, "announced");
                    self.rt.publish(TalkEvent::Announced { id, text }).await;
                }
            }
        }
    }

    /// Stop speech, end the task; the lease returns and `TalkFinished` is
    /// published when the task hands the engine back.
    async fn end(&mut self, reason: EndReason) {
        let Some(live) = self.active.as_mut() else {
            return;
        };
        if live.ending.is_some() {
            return;
        }
        live.ending = Some(reason);
        live.in_grace = false;
        live.grace_gen += 1;
        live.cancel.store(true, Ordering::Relaxed);
        for g in &mut live.timers {
            *g += 1;
        }
        let (id, session) = (live.id, live.session);
        self.sync_live();
        if let Some(v) = voice() {
            let _ = v.ask(voice::Stop { id: None }).await;
        }
        self.set_talk(session, None).await;
        self.rt
            .publish(TalkEvent::TalkState {
                id,
                state: State::Idle,
            })
            .await;
    }

    /// 145 §0.3–0.4: tell the agent the talk's spoken window (`Some(open)`)
    /// or that the talk ended (`None`).
    async fn set_talk(&self, session: SessionId, open: Option<bool>) {
        let live = open.map(|open| agent::TalkLive {
            open,
            promote_after_ms: (self.cfg.promote_after_ms > 0).then_some(self.cfg.promote_after_ms),
        });
        let Some(a) = agents() else {
            tracing::warn!("talk: set_talk skipped: agent is not running");
            return;
        };
        if let Err(e) = a.ask(agent::SetTalk { session, live }).await {
            tracing::warn!("talk: set_talk failed: {e}");
        }
    }
}

impl Message<StartTalk> for Talk {
    type Reply = Result<TalkId, String>;
    async fn handle(&mut self, m: StartTalk, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.active.is_some() {
            return Err("already talking".into());
        }
        let Some(dictation) = dictation().filter(|_| voice().is_some()) else {
            return Err("voice is disabled".into());
        };
        let rate = match (m.sink, m.sample_rate) {
            (Sink::Device, _) => voice::mic::RATE,
            (Sink::Client, Some(rate)) => rate,
            (Sink::Client, None) => return Err("sink: client needs sample_rate".into()),
        };
        // The resident `Utterer` changes hands (76 §0.10); this waits for a load.
        let mut engine = dictation
            .ask(voice::Lease)
            .await
            .map_err(|e| e.to_string())?;
        let opened = engine
            .set_rate(rate)
            .map_err(|e| format!("resampler: {e}"))
            .and_then(|()| match m.sink {
                Sink::Device => {
                    let want = match self.cfg.aec {
                        AecMode::Prefer => Aec::Vpio,
                        AecMode::Off => Aec::None,
                    };
                    Capture::open_with(want)
                        .map(|(cap, rx, aec)| (Some(cap), rx, None, aec))
                        .map_err(|e| format!("microphone: {e:#}"))
                }
                Sink::Client => {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let remote = Remote {
                        tx,
                        pending: Vec::new(),
                        chunk: rate as usize / 50,
                    };
                    Ok((None, rx, Some(remote), Aec::None))
                }
            });
        let (cap, rx, remote, aec) = match opened {
            Ok(o) => o,
            Err(e) => {
                let _ = dictation.tell(voice::Return(Some(engine))).await;
                return Err(e);
            }
        };
        let id = TalkId::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let vad_threshold = Arc::new(AtomicU32::new(voice::vad::Gate::THRESHOLD.to_bits()));
        let me = ctx.actor_ref().clone();
        let task = Task {
            me: me.clone(),
            id,
            live: *engine,
            levels: Vec::with_capacity(LEVELS),
            vad_threshold: vad_threshold.clone(),
            applied: voice::vad::Gate::THRESHOLD,
        };
        let stop = cancel.clone();
        tokio::spawn(async move {
            let (reason, engine) = tokio::task::spawn_blocking(move || task.run(cap, rx, &stop))
                .await
                .unwrap_or_else(|e| {
                    (
                        EndReason::Error {
                            message: format!("audio task panicked: {e}"),
                        },
                        None,
                    )
                });
            let _ = me
                .tell(Report {
                    id,
                    progress: Progress::Finished {
                        reason,
                        engine: Box::new(engine),
                    },
                })
                .await;
        });
        self.active = Some(Live {
            id,
            session: m.session,
            sink: m.sink,
            aec,
            policy: Policy::new(self.cfg.clone(), m.sink),
            cancel,
            vad_threshold,
            remote,
            timers: [0; 4],
            paused: false,
            ending: None,
            turn_started: None,
            tools: 0,
            owner_gen: 0,
            owner_peer: None,
            grace_gen: 0,
            in_grace: false,
            pending_need: None,
            responder: None,
            paused_briefing: None,
            ptt: Ptt::default(),
        });
        self.sync_live();
        self.rt
            .publish(TalkEvent::TalkStarted {
                id,
                session: m.session,
                sink: m.sink,
                aec,
                since_ms: 0,
            })
            .await;
        if m.sink == Sink::Device && aec == Aec::None {
            self.rt
                .publish(TalkEvent::Degraded {
                    id,
                    degradation: TalkDegradation::MicNoAec,
                })
                .await;
        }
        self.rt
            .publish(TalkEvent::TalkState {
                id,
                state: State::Listening,
            })
            .await;
        let opened = self
            .active
            .as_mut()
            .map(|l| l.policy.start())
            .unwrap_or_default();
        let me = ctx.actor_ref().clone();
        self.run(&me, opened).await;
        if let Some(open_with) = m.open_with {
            self.open_with_need(&me, m.session, open_with).await;
        }
        if let Some(TalkResponder::Briefing { id: briefing }) = m.responder
            && let Err(e) = self.attach(&me, briefing).await
        {
            tracing::warn!("talk: briefing responder: {e}");
            self.step(
                &me,
                Input::Announce("The briefing is not available right now.".into()),
            )
            .await;
        }
        Ok(id)
    }
}

impl Message<PushAudio> for Talk {
    type Reply = Result<(), String>;
    async fn handle(&mut self, m: PushAudio, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let Some(live) = self.active.as_mut().filter(|l| l.id == m.id) else {
            return Err("not talking".into());
        };
        let Some(remote) = live.remote.as_mut() else {
            return Err("not a client talk".into());
        };
        remote
            .pending
            .extend(m.pcm.iter().map(|&s| f32::from(s) / 32768.0));
        while remote.pending.len() >= remote.chunk {
            let chunk: Vec<f32> = remote.pending.drain(..remote.chunk).collect();
            remote
                .tx
                .send(Ok(chunk))
                .map_err(|_| String::from("not talking"))?;
        }
        if let Some(seq) = m.played_seq {
            let me = ctx.actor_ref().clone();
            self.step(
                &me,
                Input::PlayedSeq {
                    seq,
                    speech: m.played_speech,
                },
            )
            .await;
        }
        Ok(())
    }
}

impl Message<StopTalk> for Talk {
    type Reply = Result<(), String>;
    async fn handle(&mut self, m: StopTalk, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.active.as_ref().is_some_and(|l| l.id == m.id) {
            self.end(EndReason::Stopped).await;
        }
        Ok(())
    }
}

impl Message<SetResponder> for Talk {
    type Reply = Result<(), String>;
    async fn handle(
        &mut self,
        m: SetResponder,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let Some(live) = self
            .active
            .as_mut()
            .filter(|l| l.id == m.id && l.ending.is_none())
        else {
            return Err("not talking".into());
        };
        if let (Some(TalkResponder::Briefing { id }), Some(r)) = (&m.responder, &live.responder)
            && *id == r.id.0
        {
            return Ok(());
        }
        // Leaving (or replacing) a briefing pauses it so "brief me" resumes it, and cuts what it
        // was saying (the headset's pause, a hang-up, the panel's end).
        let mut cut = Vec::new();
        if let Some(mut r) = live.responder.take() {
            cut = responder::hush(&mut live.policy, Some(&mut r), Instant::now());
            if matches!(
                r.status,
                BriefingStatus::Running | BriefingStatus::AwaitingReadBack
            ) {
                match self.port.stop(&r.id).await {
                    Ok(state) => r.status = state.status,
                    Err(e) => tracing::warn!(briefing = %r.id, "talk: briefing stop: {e}"),
                }
            }
            live.responder = Some(r);
            live.leave_briefing();
        }
        let me = ctx.actor_ref().clone();
        self.sync_live();
        self.run(&me, cut).await;
        match m.responder {
            Some(TalkResponder::Briefing { id }) => self.attach(&me, id).await,
            None => Ok(()),
        }
    }
}

/// 248: a briefing moved — see [`Talk::follow`]. A paused briefing this talk left re-attaches
/// when it is resumed on this talk's surface (the panel's or phone sheet's resume, the headset).
impl Message<BriefingEvent> for Talk {
    type Reply = ();
    async fn handle(&mut self, ev: BriefingEvent, ctx: &mut Context<Self, Self::Reply>) {
        let Some(live) = self.active.as_ref().filter(|l| l.ending.is_none()) else {
            return;
        };
        let attached = live.responder.as_ref().is_some_and(|r| r.id == ev.briefing);
        let resumed_here = live.responder.is_none()
            && matches!(ev.event, BriefingEventKind::Resumed)
            && live.paused_briefing.as_ref() == Some(&ev.briefing)
            && ev.surface == briefing_surface(live.sink);
        let me = ctx.actor_ref().clone();
        if attached {
            self.follow(&me).await;
        } else if resumed_here && let Err(e) = self.attach(&me, ev.briefing.0).await {
            tracing::warn!("talk: briefing resume: {e}");
        }
    }
}

impl Message<PushToTalk> for Talk {
    type Reply = Result<(), String>;
    async fn handle(&mut self, m: PushToTalk, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let Some(live) = self.active.as_mut().filter(|l| l.id == m.id) else {
            return Err("not talking".into());
        };
        live.ptt.down = m.down;
        Ok(())
    }
}

impl Talk {
    fn watch_peer(me: ActorRef<Self>, id: TalkId, generation: u64, peer: rpc_core::RpcPeer) {
        tokio::spawn(async move {
            peer.closed().await;
            let _ = me.tell(PeerClosed { id, generation }).await;
        });
    }
}

impl Message<BindPeer> for Talk {
    type Reply = Result<(), String>;
    async fn handle(&mut self, m: BindPeer, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let Some(live) = self
            .active
            .as_mut()
            .filter(|l| l.id == m.id && l.ending.is_none())
        else {
            return Err("not talking".into());
        };
        live.owner_gen += 1;
        live.owner_peer = Some(m.peer.id());
        live.in_grace = false;
        live.grace_gen += 1;
        Self::watch_peer(ctx.actor_ref().clone(), m.id, live.owner_gen, m.peer);
        Ok(())
    }
}

impl Message<ReattachTalk> for Talk {
    type Reply = Result<Active, String>;
    async fn handle(
        &mut self,
        m: ReattachTalk,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let Some(live) = self
            .active
            .as_mut()
            .filter(|l| l.id == m.id && l.ending.is_none())
        else {
            return Err("not talking".into());
        };
        if live.sink != Sink::Client {
            return Err("not a client talk".into());
        }
        let snapshot = Active {
            id: live.id,
            session: live.session,
            state: live.policy.state,
            aec: live.aec,
        };
        if live.owner_peer == Some(m.peer.id()) && !live.in_grace {
            return Ok(snapshot);
        }
        live.owner_gen += 1;
        live.owner_peer = Some(m.peer.id());
        live.in_grace = false;
        live.grace_gen += 1;
        Self::watch_peer(ctx.actor_ref().clone(), m.id, live.owner_gen, m.peer);
        tracing::info!(id = %live.id, "talk: client peer reattached");
        Ok(snapshot)
    }
}

impl Message<PeerClosed> for Talk {
    type Reply = ();
    async fn handle(&mut self, m: PeerClosed, ctx: &mut Context<Self, Self::Reply>) {
        let Some(live) = self
            .active
            .as_mut()
            .filter(|l| l.id == m.id && l.ending.is_none() && l.owner_gen == m.generation)
        else {
            return;
        };
        if live.sink == Sink::Device {
            self.end(EndReason::Disconnected).await;
            return;
        }
        live.in_grace = true;
        live.grace_gen += 1;
        let generation = live.grace_gen;
        let grace = self.reconnect_grace;
        let me = ctx.actor_ref().clone();
        tracing::info!(
            id = %m.id,
            grace_ms = grace.as_millis() as u64,
            "talk: client peer closed; entering reconnect grace"
        );
        tokio::spawn(async move {
            tokio::time::sleep(grace).await;
            let _ = me
                .tell(GraceExpired {
                    id: m.id,
                    generation,
                })
                .await;
        });
    }
}

impl Message<GraceExpired> for Talk {
    type Reply = ();
    async fn handle(&mut self, m: GraceExpired, _: &mut Context<Self, Self::Reply>) {
        if self.active.as_ref().is_some_and(|l| {
            l.id == m.id && l.ending.is_none() && l.in_grace && l.grace_gen == m.generation
        }) {
            tracing::info!(id = %m.id, "talk: client reconnect grace expired; ending talk");
            self.end(EndReason::Disconnected).await;
        }
    }
}

/// Snapshot of the live (non-ending) talk without querying dictation model state.
pub struct LiveTalk;

impl Message<LiveTalk> for Talk {
    type Reply = Option<Active>;
    async fn handle(&mut self, _: LiveTalk, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.live_snapshot()
    }
}

/// Subscribe to lock-free snapshots of the live (non-ending) talk.
///
/// Reflects [`Talk`]'s active call state without blocking behind an in-flight
/// [`StartTalk`] (e.g. while leasing the STT model before the call connects).
pub struct WatchLiveTalk;

impl Message<WatchLiveTalk> for Talk {
    type Reply = tokio::sync::watch::Receiver<Option<Active>>;
    async fn handle(
        &mut self,
        _: WatchLiveTalk,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.live_tx.subscribe()
    }
}

/// Session id of the currently connected, active Talk call, if any.
///
/// A call that is starting / not yet connected (`None` or [`State::Idle`]) or already
/// ending (filtered out by [`LiveTalk`] and [`WatchLiveTalk`]) does **not** count as
/// active, so notification callers fail open until speech is actually live on the call.
pub fn active_call_session(live: Option<&Active>) -> Option<SessionId> {
    live.filter(|a| a.state != State::Idle).map(|a| a.session)
}

impl Message<TalkStatus> for Talk {
    type Reply = TalkState;
    async fn handle(&mut self, _: TalkStatus, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        // The streaming model is the `Dictation` actor's; the talk only leases it.
        let model = match dictation() {
            Some(d) => d
                .ask(voice::DictationStatus)
                .await
                .map(|s| s.model)
                .unwrap_or_default(),
            None => ModelState::Missing,
        };
        TalkState {
            active: self.active.as_ref().map(|l| Active {
                id: l.id,
                session: l.session,
                state: if l.ending.is_some() {
                    State::Idle
                } else {
                    l.policy.state
                },
                aec: l.aec,
            }),
            model,
        }
    }
}

impl Message<Report> for Talk {
    type Reply = ();
    async fn handle(&mut self, m: Report, ctx: &mut Context<Self, Self::Reply>) {
        let Some(live) = self.active.as_mut().filter(|l| l.id == m.id) else {
            return;
        };
        // A stopping talk's flush still yields text; only `Finished` matters now.
        if live.ending.is_some() && !matches!(m.progress, Progress::Finished { .. }) {
            return;
        }
        // 248 §5.7: a push-to-talk briefing hears the mic only while the voice key is held.
        if !live.ptt_pass(&m.progress) {
            return;
        }
        let me = ctx.actor_ref().clone();
        match m.progress {
            Progress::Onset => self.step(&me, Input::Onset).await,
            Progress::Close => self.step(&me, Input::Close).await,
            Progress::Text {
                utterance,
                text,
                is_final,
            } => {
                self.step(
                    &me,
                    Input::Text {
                        utterance,
                        text,
                        is_final,
                    },
                )
                .await;
            }
            Progress::Level(rms) => {
                self.rt
                    .publish(TalkEvent::TalkLevel { id: m.id, rms })
                    .await
            }
            Progress::Finished { reason, engine } => {
                let live = self.active.take().expect("checked");
                self.sync_live();

                // The engine goes back; `None` (the model died under the lease)
                // frees the slot and marks the model missing so the next use reloads.
                if let Some(d) = dictation() {
                    let _ = d.tell(voice::Return((*engine).map(Box::new))).await;
                }
                if let Some(v) = voice() {
                    let _ = v.ask(voice::Stop { id: None }).await;
                }
                self.rt
                    .publish(TalkEvent::TalkFinished {
                        id: live.id,
                        reason: live.ending.unwrap_or(reason),
                    })
                    .await;
            }
        }
    }
}

impl Message<Fired> for Talk {
    type Reply = ();
    async fn handle(&mut self, m: Fired, ctx: &mut Context<Self, Self::Reply>) {
        let live = self
            .active
            .as_ref()
            .filter(|l| l.id == m.id && l.ending.is_none());
        if live.is_some_and(|l| l.timers[slot(m.timer)] == m.generation) {
            let me = ctx.actor_ref().clone();
            self.step(&me, Input::Timer(m.timer)).await;
        }
    }
}

impl Message<AgentEvent> for Talk {
    type Reply = ();
    async fn handle(&mut self, ev: AgentEvent, ctx: &mut Context<Self, Self::Reply>) {
        // 248: in responder mode the briefing, not the session's turn, speaks.
        let Some(live) = self
            .active
            .as_mut()
            .filter(|l| l.ending.is_none() && l.responder.is_none())
        else {
            return;
        };
        let input = match ev {
            AgentEvent::TextDelta { session, text, .. } if session == live.session => {
                Input::Delta(text.to_string())
            }
            // A tool call or injected message (including `<surface_error>` correction
            // rounds) closes the open markdown block so the next assistant reply starts
            // fresh rather than gluing onto the previous one.
            AgentEvent::ToolCallPending { session, .. }
            | AgentEvent::InputInjected { session, .. }
                if session == live.session =>
            {
                Input::BlockEnd
            }
            // 145 §0.2: outstanding calls of the turn, as a running count — a
            // `Finished` for a call that began before the talk cannot go below 0.
            AgentEvent::ToolCallStarted { session, .. } if session == live.session => {
                live.tools += 1;
                Input::Tools(live.tools)
            }
            AgentEvent::ToolCallFinished { session, .. } if session == live.session => {
                live.tools = live.tools.saturating_sub(1);
                Input::Tools(live.tools)
            }
            AgentEvent::TurnStarted {
                session, turn_seq, ..
            } if session == live.session => {
                live.turn_started = Some(Instant::now());
                live.tools = 0;
                Input::TurnStarted(turn_seq)
            }
            AgentEvent::TurnFinished {
                session,
                stop_reason,
                ..
            } if session == live.session => {
                live.tools = 0;
                Input::TurnFinished(stop_reason)
            }
            // Talk-status: the agent's `set_status` line is heard as it is set (the
            // title never is).
            AgentEvent::StatusChanged {
                session, status, ..
            } if session == live.session => Input::Status(status),
            _ => return,
        };
        let me = ctx.actor_ref().clone();
        self.step(&me, input).await;
    }
}

/// 145 §0.6: an approval on the talk's session is announced, not answered.
/// The sentence names the tool and, for `shell`, the command cut to 80 chars,
/// after the secret scrubber.
impl Message<tools::ApprovalRequested> for Talk {
    type Reply = ();
    async fn handle(&mut self, m: tools::ApprovalRequested, ctx: &mut Context<Self, Self::Reply>) {
        if !self
            .active
            .as_ref()
            .is_some_and(|l| l.ending.is_none() && l.session == m.session && l.responder.is_none())
        {
            return;
        }
        let me = ctx.actor_ref().clone();
        self.step(&me, Input::Approval(approval_summary(&m.tool, &m.args)))
            .await;
    }
}

/// `"{tool}"`, plus `": {command}"` for `shell` (≤ 80 chars), secrets redacted.
fn approval_summary(tool: &str, args: &serde_json::Value) -> String {
    let mut s = tool.to_owned();
    if tool == "shell"
        && let Some(cmd) = args.get("command").and_then(|c| c.as_str())
    {
        let cmd = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut cut: String = cmd.chars().take(80).collect();
        if cut.len() < cmd.len() {
            cut.push('…');
        }
        s = format!("{s}: {cut}");
    }
    tools::secrets::redact(&s).into_owned()
}

impl Message<VoiceEvent> for Talk {
    type Reply = ();
    async fn handle(&mut self, ev: VoiceEvent, ctx: &mut Context<Self, Self::Reply>) {
        let Some(live) = self.active.as_ref().filter(|l| l.ending.is_none()) else {
            return;
        };
        let input = match ev {
            VoiceEvent::SpeechStarted { id, session, .. } if session == live.session => {
                Input::SpeechStarted(id)
            }
            VoiceEvent::SpeechFinished {
                id,
                session,
                reason,
                ..
            } if session == live.session => Input::SpeechFinished {
                speech: id,
                done: reason == voice::FinishReason::Done,
            },
            VoiceEvent::SpeechAudio {
                id, session, seq, ..
            } if session == live.session && live.sink == Sink::Client => {
                Input::Packet { speech: id, seq }
            }
            _ => return,
        };
        let me = ctx.actor_ref().clone();
        self.step(&me, input).await;
    }
}

impl Message<CloseTree> for Talk {
    type Reply = CloseAck;
    /// The talk's session is closing (76 §0.10): end it.
    async fn handle(&mut self, m: CloseTree, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self
            .active
            .as_ref()
            .is_some_and(|l| m.subtree.contains(&l.session))
        {
            self.end(EndReason::SessionClosed).await;
        }
        CloseAck::ok("talk")
    }
}

/// The audio task (76 §4.2): one blocking thread reading the source, the VAD
/// running in every state, edges and text told to the actor.
struct Task {
    me: ActorRef<Talk>,
    id: TalkId,
    live: Utterer,
    levels: Vec<f32>,
    /// The actor's wish (`f32` bits): `talk.barge_in_vad` while the agent speaks.
    vad_threshold: Arc<AtomicU32>,
    /// What the gate has; the lease goes back at [`voice::vad::Gate::THRESHOLD`].
    applied: f32,
}

impl Task {
    fn report(&self, progress: Progress) {
        let _ = self
            .me
            .tell(Report {
                id: self.id,
                progress,
            })
            .blocking_send();
    }

    /// Read until cancel or failure; flush; hand the engine back.
    fn run(
        mut self,
        cap: Option<Capture>,
        rx: Receiver<Chunk>,
        cancel: &AtomicBool,
    ) -> (EndReason, Option<Utterer>) {
        let reason = loop {
            if cancel.load(Ordering::Relaxed) || !self.me.is_alive() {
                break Ok(EndReason::Stopped);
            }
            let chunk = match rx.recv_timeout(POLL) {
                Ok(Ok(c)) => c,
                Ok(Err(m)) => {
                    break Ok(EndReason::Error {
                        message: format!("microphone: {m}"),
                    });
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    break Ok(EndReason::Error {
                        message: "audio source closed".into(),
                    });
                }
            };
            if let Err(e) = self.chunk(&chunk) {
                break Err(e);
            }
        };
        drop(cap);
        self.live.set_vad_threshold(voice::vad::Gate::THRESHOLD);
        match reason.and_then(|r| self.live.close().map(|texts| (r, texts))) {
            Ok((reason, texts)) => {
                self.texts(texts);
                self.live.reset();
                (reason, Some(self.live))
            }
            Err(e) => {
                let message = format!("{e:#}");
                tracing::warn!("talk: audio: {message}");
                (EndReason::Error { message }, None)
            }
        }
    }

    /// One 20 ms chunk: level, edges, text.
    fn chunk(&mut self, pcm: &[f32]) -> anyhow::Result<()> {
        let rms = (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len().max(1) as f32).sqrt();
        self.levels.push(rms.min(1.0));
        if self.levels.len() == LEVELS {
            let levels = std::mem::take(&mut self.levels);
            if let Ok(rms) = <[f32; LEVELS]>::try_from(levels) {
                self.report(Progress::Level(rms));
            }
        }
        let wanted = f32::from_bits(self.vad_threshold.load(Ordering::Relaxed));
        if wanted != self.applied {
            self.live.set_vad_threshold(wanted);
            self.applied = wanted;
            tracing::debug!(threshold = wanted, "talk: vad threshold");
        }
        let was_open = self.live.is_open();
        let texts = self.live.chunk(pcm)?;
        // An utterance is at least ONSET + CLOSE long: one edge per chunk at most.
        match (was_open, self.live.is_open()) {
            (false, true) => self.report(Progress::Onset),
            (true, false) => self.report(Progress::Close),
            _ => {}
        }
        self.texts(texts);
        Ok(())
    }

    fn texts(&self, texts: Vec<voice::live::Text>) {
        for t in texts {
            self.report(Progress::Text {
                utterance: t.utterance,
                text: t.text,
                is_final: t.is_final,
            });
        }
    }
}

/// The plugin (76 §4): registers [`Talk`] as [`TALK_ACTOR`], subscribes it
/// to the agent's and voice's events, joins the session lifecycle and
/// registers the `[spoken, N s]` prompt block when `talk.enabled`.
pub struct TalkPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for TalkPlugin {
    fn name(&self) -> &'static str {
        "talk"
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let cfg: TalkConfig = rt.section("talk").unwrap_or_else(|e| {
            tracing::debug!("no [talk] config section, using defaults: {e}");
            TalkConfig::default()
        });
        if !cfg.enabled {
            tracing::info!("talk disabled by config");
            return Ok(());
        }
        let actor =
            Talk::spawn_with_mailbox(Talk::new(rt.clone(), cfg), runtime::subscriber_mailbox());
        actor.register(TALK_ACTOR)?;
        rt.subscribe::<Talk, AgentEvent>(&actor).await;
        rt.subscribe::<Talk, VoiceEvent>(&actor).await;
        rt.subscribe::<Talk, tools::ApprovalRequested>(&actor).await;
        rt.subscribe::<Talk, BriefingEvent>(&actor).await;
        let rt = rt.clone();
        tokio::spawn(async move {
            if let Some(reg) = rt
                .lookup_when::<tools::ToolRegistry>(tools::REGISTRY_ACTOR)
                .await
            {
                let _ = reg
                    .ask(RegisterLifecycle {
                        owner: "talk",
                        opened: None,
                        close: actor.reply_recipient(),
                    })
                    .await;
                let _ = reg
                    .ask(tools::RegisterPrompt {
                        plugin: "talk",
                        text: PROMPT.to_owned(),
                    })
                    .await;
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire shape frontends code against (76 §4.9, §5.1): tagged events,
    /// snake_case enums, `final` on `Heard`, transparent ids.
    #[test]
    fn wire_shape() {
        let id = TalkId::new();
        let v = serde_json::to_value(TalkEvent::Heard {
            id,
            utterance: 2,
            text: "hi".into(),
            is_final: true,
        })
        .unwrap();
        assert_eq!(v["type"], "Heard");
        assert_eq!(v["final"], true);
        assert_eq!(v["id"], id.to_string());

        let v = serde_json::to_value(TalkEvent::TalkFinished {
            id,
            reason: EndReason::Error {
                message: "mic".into(),
            },
        })
        .unwrap();
        assert_eq!(v["reason"]["reason"], "error");
        assert_eq!(v["reason"]["message"], "mic");

        let s: StartTalk = serde_json::from_str(&format!(
            r#"{{"session":"{}","sink":"client","sample_rate":48000}}"#,
            SessionId::new()
        ))
        .unwrap();
        assert_eq!(s.sink, Sink::Client);
        assert_eq!(serde_json::to_value(Sink::Device).unwrap(), "device");
        assert_eq!(serde_json::to_value(State::Listening).unwrap(), "listening");
        assert_eq!(serde_json::to_value(Aec::None).unwrap(), "none");
        assert_eq!(serde_json::to_value(Aec::Vpio).unwrap(), "vpio");
        assert_eq!(id.to_string().parse::<TalkId>().unwrap(), id);
        // 145 §2.3.
        assert_eq!(serde_json::to_value(State::Working).unwrap(), "working");
        let v = serde_json::to_value(TalkEvent::Announced {
            id,
            text: "Waiting.".into(),
        })
        .unwrap();
        assert_eq!(v["type"], "Announced");
        assert_eq!(v["text"], "Waiting.");
    }

    /// Every §4.10 enum key deserializes and the defaults are the doc's.
    #[test]
    fn config_defaults() {
        let cfg: TalkConfig =
            serde_json::from_str(r#"{"hold":"none","aec":"off","turn_model":"smart-turn"}"#)
                .unwrap();
        assert_eq!(
            (cfg.hold, cfg.aec, cfg.turn_model),
            (Hold::None, AecMode::Off, TurnModel::SmartTurn)
        );
        assert_eq!(cfg.barge_in_min_ms, 400);
        assert_eq!((cfg.end_of_turn_ms, cfg.end_of_turn_punct_ms), (700, 250));
        assert_eq!(cfg.barge_in_vad, 0.7);
        assert_eq!(cfg.backchannels.len(), 15);
        assert!(cfg.enabled);
        assert_eq!(cfg.promote_after_ms, 5000);
    }

    /// FIX-1: the model is a voice in the room — it says things, it does not
    /// message people the user mentions.
    #[test]
    fn prompt_says_it_is_heard_aloud_and_not_a_messenger() {
        assert!(PROMPT.starts_with("## Live talk\n"));
        assert!(PROMPT.contains("aloud"));
        assert!(PROMPT.contains("Do not send messages"));
        // 145 §0.7–0.9 and the prompt lines of §0.2–0.4.
        for rule in [
            "the rest is on screen",
            "Never say tag names or tool identifiers aloud",
            "one sentence for all of them",
            "promoted to a job",
            "never wait for it or poll",
            "one sentence per minute per job",
            "joins the running turn",
        ] {
            assert!(PROMPT.contains(rule), "{rule}");
        }
    }

    /// 145 §0.6: the announce names the tool and, for `shell`, the command
    /// cut to 80 chars with whitespace collapsed; other tools' args stay private.
    #[test]
    fn approval_summary_names_tool_and_short_command() {
        assert_eq!(
            approval_summary("write_file", &serde_json::json!({"path": "/etc/x"})),
            "write_file"
        );
        assert_eq!(
            approval_summary(
                "shell",
                &serde_json::json!({"command": "git  push\n origin main"})
            ),
            "shell: git push origin main"
        );
        let long = "x".repeat(100);
        let s = approval_summary("shell", &serde_json::json!({ "command": long }));
        assert_eq!(s.chars().count(), "shell: ".len() + 81);
        assert!(s.ends_with('…'));
        assert_eq!(approval_summary("shell", &serde_json::json!({})), "shell");
    }

    /// Spawn a `Talk` actor with a live talk and a lightweight mock audio task
    /// (no STT/TTS models needed) to test peer binding, reconnect grace, and reattach.
    async fn spawn_live_for_test(
        sink: Sink,
        grace: Duration,
    ) -> (
        ActorRef<Talk>,
        TalkId,
        SessionId,
        Arc<AtomicBool>,
        tokio::sync::mpsc::UnboundedReceiver<TalkEvent>,
    ) {
        spawn_live_with(sink, grace, responder::actor_port()).await
    }

    /// [`spawn_live_for_test`] answering responder mode through `port`. The talk reports no
    /// echo cancellation (`Aec::None`).
    async fn spawn_live_with(
        sink: Sink,
        grace: Duration,
        port: Arc<dyn BriefingPort>,
    ) -> (
        ActorRef<Talk>,
        TalkId,
        SessionId,
        Arc<AtomicBool>,
        tokio::sync::mpsc::UnboundedReceiver<TalkEvent>,
    ) {
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let id = TalkId::new();
        let session = SessionId::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let remote = (sink == Sink::Client).then(|| {
            let (tx, _rx) = std::sync::mpsc::channel();
            Remote {
                tx,
                pending: Vec::new(),
                chunk: 320,
            }
        });
        let cfg = TalkConfig::default();
        let mut policy = Policy::new(cfg.clone(), sink);
        let _ = policy.start();
        let mut talk = Talk::new(rt.clone(), cfg);
        talk.reconnect_grace = grace;
        talk.port = port;
        talk.active = Some(Live {
            id,
            session,
            sink,
            aec: Aec::None,
            policy,
            cancel: cancel.clone(),
            vad_threshold: Arc::new(AtomicU32::new(voice::vad::Gate::THRESHOLD.to_bits())),
            remote,
            timers: [0; 4],
            paused: false,
            ending: None,
            turn_started: None,
            tools: 0,
            owner_gen: 0,
            owner_peer: None,
            grace_gen: 0,
            in_grace: false,
            pending_need: None,
            responder: None,
            paused_briefing: None,
            ptt: Ptt::default(),
        });
        talk.sync_live();

        // Capture `TalkEvent`s published on `rt`.
        let (ev_tx, ev_rx) = tokio::sync::mpsc::unbounded_channel();
        #[derive(kameo::Actor)]
        struct Collector(tokio::sync::mpsc::UnboundedSender<TalkEvent>);
        impl Message<TalkEvent> for Collector {
            type Reply = ();
            async fn handle(&mut self, ev: TalkEvent, _: &mut Context<Self, Self::Reply>) {
                let _ = self.0.send(ev);
            }
        }
        let collector = Collector::spawn(Collector(ev_tx));
        rt.subscribe::<Collector, TalkEvent>(&collector).await;

        let actor = Talk::spawn(talk);
        let me = actor.clone();
        let stop = cancel.clone();
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let _ = me
                .tell(Report {
                    id,
                    progress: Progress::Finished {
                        reason: EndReason::Stopped,
                        engine: Box::new(None),
                    },
                })
                .await;
        });

        (actor, id, session, cancel, ev_rx)
    }

    #[tokio::test]
    async fn client_peer_close_enters_grace_and_reattach_preserves_talk() {
        let grace = Duration::from_millis(200);
        let (actor, id, session, cancel, mut ev_rx) =
            spawn_live_for_test(Sink::Client, grace).await;

        let (peer1, guard1) = rpc_core::RpcPeer::open_remote();
        actor.ask(BindPeer { id, peer: peer1 }).await.unwrap();

        // Drop peer1 (simulates Wi-Fi drop while screen is locked).
        drop(guard1);
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Talk must still be active during the grace window.
        assert!(
            !cancel.load(Ordering::Relaxed),
            "talk must survive during grace"
        );
        let st = actor.ask(TalkStatus).await.unwrap();
        assert_eq!(st.active.as_ref().map(|a| a.id), Some(id));
        assert_eq!(st.active.as_ref().map(|a| a.state), Some(State::Listening));

        // New connection reattaches before grace expires.
        let (peer2, _guard2) = rpc_core::RpcPeer::open_remote();
        let active = actor
            .ask(ReattachTalk {
                id,
                peer: peer2.clone(),
            })
            .await
            .expect("reattach within grace must succeed");
        assert_eq!(active.id, id);
        assert_eq!(active.session, session);

        // Idempotent reattach from the same already-attached peer succeeds.
        let active2 = actor
            .ask(ReattachTalk { id, peer: peer2 })
            .await
            .expect("idempotent reattach must succeed");
        assert_eq!(active2.id, id);

        // Wait past the original grace deadline: talk must STILL be alive!
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            !cancel.load(Ordering::Relaxed),
            "cancelled grace timer must not stop talk"
        );
        let st2 = actor.ask(TalkStatus).await.unwrap();
        assert_eq!(st2.active.as_ref().map(|a| a.id), Some(id));
        assert!(
            ev_rx.try_recv().is_err(),
            "no TalkFinished should have fired"
        );
    }

    #[tokio::test]
    async fn client_peer_close_past_grace_cleans_up_with_disconnected() {
        let grace = Duration::from_millis(80);
        let (actor, id, _session, cancel, mut ev_rx) =
            spawn_live_for_test(Sink::Client, grace).await;

        let (peer1, guard1) = rpc_core::RpcPeer::open_remote();
        actor.ask(BindPeer { id, peer: peer1 }).await.unwrap();

        // Drop peer1 and do NOT reattach.
        drop(guard1);
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(!cancel.load(Ordering::Relaxed), "still inside grace");

        // Wait past grace deadline.
        let finished = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Some(TalkEvent::TalkFinished { id: fid, reason }) = ev_rx.recv().await {
                    break (fid, reason);
                }
            }
        })
        .await
        .expect("TalkFinished must publish after grace expires");

        assert_eq!(finished.0, id);
        assert_eq!(finished.1, EndReason::Disconnected);
        assert!(cancel.load(Ordering::Relaxed));
        let st = actor.ask(TalkStatus).await.unwrap();
        assert!(st.active.is_none());

        // Reattaching after cleanup fails.
        let (peer2, _guard2) = rpc_core::RpcPeer::open_remote();
        let err = actor
            .ask(ReattachTalk { id, peer: peer2 })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not talking"), "got: {err}");
    }

    #[tokio::test]
    async fn client_reattach_before_old_peer_closes_ignores_stale_close() {
        let grace = Duration::from_millis(80);
        let (actor, id, _session, cancel, _ev_rx) = spawn_live_for_test(Sink::Client, grace).await;

        let (peer1, guard1) = rpc_core::RpcPeer::open_remote();
        actor.ask(BindPeer { id, peer: peer1 }).await.unwrap();

        // New connection takes over before old half-open socket closes.
        let (peer2, guard2) = rpc_core::RpcPeer::open_remote();
        actor
            .ask(ReattachTalk { id, peer: peer2 })
            .await
            .expect("takeover reattach must succeed");

        // Now old socket finally closes: must NOT trigger grace or end talk.
        drop(guard1);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !cancel.load(Ordering::Relaxed),
            "stale peer1 close must not stop talk owned by peer2"
        );

        // When peer2 closes later, a fresh grace starts and eventually cleans up.
        drop(guard2);
        tokio::time::sleep(Duration::from_millis(160)).await;
        assert!(cancel.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn device_sink_stops_immediately_and_rejects_reattach() {
        let grace = Duration::from_secs(15);
        let (actor, id, _session, cancel, mut ev_rx) =
            spawn_live_for_test(Sink::Device, grace).await;

        let (peer1, guard1) = rpc_core::RpcPeer::open();
        actor.ask(BindPeer { id, peer: peer1 }).await.unwrap();

        // Reattach on a device sink is refused.
        let (peer2, _guard2) = rpc_core::RpcPeer::open();
        let err = actor
            .ask(ReattachTalk { id, peer: peer2 })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not a client talk"), "got: {err}");

        // Dropping peer1 ends device talk immediately (no 15s grace).
        drop(guard1);
        let finished = tokio::time::timeout(Duration::from_millis(300), async {
            loop {
                if let Some(TalkEvent::TalkFinished { id: fid, reason }) = ev_rx.recv().await {
                    break (fid, reason);
                }
            }
        })
        .await
        .expect("device sink must end immediately on peer close");
        assert_eq!(finished.0, id);
        assert_eq!(finished.1, EndReason::Disconnected);
        assert!(cancel.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn stop_talk_during_grace_ends_as_stopped_and_rejects_late_reattach() {
        let grace = Duration::from_millis(200);
        let (actor, id, _session, cancel, mut ev_rx) =
            spawn_live_for_test(Sink::Client, grace).await;

        let (peer1, guard1) = rpc_core::RpcPeer::open_remote();
        actor.ask(BindPeer { id, peer: peer1 }).await.unwrap();
        drop(guard1);
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Explicit StopTalk while in grace ends with Stopped, not Disconnected.
        actor.ask(StopTalk { id }).await.unwrap();
        let finished = tokio::time::timeout(Duration::from_millis(300), async {
            loop {
                if let Some(TalkEvent::TalkFinished { id: fid, reason }) = ev_rx.recv().await {
                    break (fid, reason);
                }
            }
        })
        .await
        .expect("TalkFinished must publish on StopTalk");
        assert_eq!(finished.0, id);
        assert_eq!(finished.1, EndReason::Stopped);
        assert!(cancel.load(Ordering::Relaxed));

        let (peer2, _guard2) = rpc_core::RpcPeer::open_remote();
        let err = actor
            .ask(ReattachTalk { id, peer: peer2 })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not talking"), "got: {err}");
    }

    struct TestOpenWith(TalkOpenWith);
    impl Message<TestOpenWith> for Talk {
        type Reply = ();
        async fn handle(&mut self, m: TestOpenWith, ctx: &mut Context<Self, Self::Reply>) {
            let Some(session) = self.active.as_ref().map(|l| l.session) else {
                return;
            };
            let me = ctx.actor_ref().clone();
            self.open_with_need(&me, session, m.0).await;
        }
    }

    struct TestSpeak {
        utterance: u32,
        text: String,
    }
    impl Message<TestSpeak> for Talk {
        type Reply = ();
        async fn handle(&mut self, m: TestSpeak, ctx: &mut Context<Self, Self::Reply>) {
            let me = ctx.actor_ref().clone();
            self.step(&me, Input::Onset).await;
            self.step(
                &me,
                Input::Text {
                    utterance: m.utterance,
                    text: m.text,
                    is_final: true,
                },
            )
            .await;
            self.step(&me, Input::Close).await;
            self.step(&me, Input::Timer(Timer::EndOfTurn)).await;
        }
    }

    struct TestHasPendingNeed;
    impl Message<TestHasPendingNeed> for Talk {
        type Reply = bool;
        async fn handle(
            &mut self,
            _: TestHasPendingNeed,
            _: &mut Context<Self, Self::Reply>,
        ) -> bool {
            self.active
                .as_ref()
                .is_some_and(|l| l.pending_need.is_some())
        }
    }

    struct TestLedgerSentences;
    impl Message<TestLedgerSentences> for Talk {
        type Reply = Vec<String>;
        async fn handle(
            &mut self,
            _: TestLedgerSentences,
            _: &mut Context<Self, Self::Reply>,
        ) -> Vec<String> {
            self.active
                .as_ref()
                .map(|l| {
                    l.policy
                        .ledger
                        .sentences
                        .iter()
                        .map(|s| s.text.clone())
                        .collect()
                })
                .unwrap_or_default()
        }
    }

    fn drain_events(rx: &mut tokio::sync::mpsc::UnboundedReceiver<TalkEvent>) -> Vec<TalkEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    #[tokio::test]
    async fn call_without_open_with_does_not_announce_or_intercept() {
        let (actor, id, _session, _cancel, mut ev_rx) =
            spawn_live_for_test(Sink::Client, Duration::from_secs(5)).await;

        assert!(!actor.ask(TestHasPendingNeed).await.unwrap());
        let events = drain_events(&mut ev_rx);
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, TalkEvent::Announced { .. })),
            "without open_with, call must not speak an opener: {events:?}"
        );

        let st = actor.ask(TalkStatus).await.unwrap();
        assert_eq!(st.active.as_ref().map(|a| a.state), Some(State::Listening));
        actor.ask(StopTalk { id }).await.unwrap();
    }

    #[tokio::test]
    async fn call_with_open_with_speaks_first_and_routes_ask_and_approval() {
        // Spawn and register real AskUser and Approval actors for this fake-call test.
        let rt = Runtime::new(
            figment::Figment::new(),
            std::env::temp_dir().join(format!("talk-open-with-{}", uuid::Uuid::new_v4())),
        );
        let ask_actor =
            tools::AskUser::spawn(tools::AskUser::new(rt.clone(), Duration::from_secs(30)));
        ask_actor
            .register(tools::ASK_ACTOR)
            .expect("register ask actor");
        let approval_actor =
            tools::Approval::spawn(tools::Approval::new(rt.clone(), Duration::from_secs(30)));
        approval_actor
            .register(tools::APPROVAL_ACTOR)
            .expect("register approval actor");

        // --- 1. Ask flow: agent speaks question + options first, spoken answer resolves AskUser ---
        let (actor, id, session, _cancel, mut ev_rx) =
            spawn_live_for_test(Sink::Client, Duration::from_secs(5)).await;

        let ask_actor_bg = ask_actor.clone();
        let ask_task = tokio::spawn(async move {
            ask_actor_bg
                .ask(tools::ask::Request {
                    session,
                    questions: vec![tools::Question {
                        id: "target".into(),
                        question: "Which target should I deploy?".into(),
                        options: vec![
                            tools::Choice {
                                label: "Staging".into(),
                                description: None,
                            },
                            tools::Choice {
                                label: "Production".into(),
                                description: None,
                            },
                        ],
                        recommended: None,
                        if_yes: None,
                        if_no: None,
                    }],
                    call_id: None,
                })
                .await
                .unwrap()
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let pending_asks = ask_actor.ask(tools::PendingAsks).await.unwrap();
        assert_eq!(pending_asks.len(), 1);
        let ask_id = pending_asks[0].id;

        actor
            .ask(TestOpenWith(TalkOpenWith::NeedsYou {
                attention: format!("ask:{}", ask_id.0),
            }))
            .await
            .unwrap();
        assert!(actor.ask(TestHasPendingNeed).await.unwrap());

        let events = drain_events(&mut ev_rx);
        let announced = events.iter().find_map(|e| match e {
            TalkEvent::Announced { text, .. } => Some(text.as_str()),
            _ => None,
        });
        assert!(
            announced.is_some_and(
                |t| t.contains("Which target should I deploy?") && t.contains("Staging")
            ),
            "expected opening question announcement, got: {events:?}"
        );

        // With no Voice actor in unit tests, Speak fails cleanly and returns Policy to Listening.
        let st = actor.ask(TalkStatus).await.unwrap();
        assert_eq!(st.active.as_ref().map(|a| a.state), Some(State::Listening));

        // User speaks their answer -> resolves the pending AskUser directly.
        actor
            .ask(TestSpeak {
                utterance: 1,
                text: "Staging".into(),
            })
            .await
            .unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(2), ask_task)
            .await
            .expect("ask should resolve")
            .unwrap();
        let answers = outcome.answers.expect("ask answered");
        assert_eq!(answers, vec![tools::Answer::Choice { index: 0 }]);
        assert!(!actor.ask(TestHasPendingNeed).await.unwrap());
        actor.ask(StopTalk { id }).await.unwrap();

        // --- 2. Approval flow: confirm-before-approve on yes, immediate deny on clear no ---
        let (actor, id, session, _cancel, mut ev_rx) =
            spawn_live_for_test(Sink::Client, Duration::from_secs(5)).await;
        let app_actor_bg = approval_actor.clone();
        let app_task = tokio::spawn(async move {
            app_actor_bg
                .ask(tools::approval::RequestApproval {
                    session,
                    tool: "shell".into(),
                    args: serde_json::json!({"command": "git push origin main"}),
                    risk: tools::Risk::Mutating,
                    call_id: None,
                    always_ask: None,
                    secret_reads: Vec::new(),
                    root_session: None,
                })
                .await
                .unwrap()
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let pending_apps = approval_actor.ask(tools::PendingApprovals).await.unwrap();
        assert_eq!(pending_apps.len(), 1);
        let app_id = pending_apps[0].id;

        actor
            .ask(TestOpenWith(TalkOpenWith::NeedsYou {
                attention: format!("approval:{}", app_id.0),
            }))
            .await
            .unwrap();
        let events = drain_events(&mut ev_rx);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, TalkEvent::Announced { text, .. } if text.contains("shell"))),
            "expected opening approval announcement: {events:?}"
        );

        // First "yes" MUST repeat back and ask for confirmation instead of approving immediately.
        actor
            .ask(TestSpeak {
                utterance: 1,
                text: "yes".into(),
            })
            .await
            .unwrap();
        let events = drain_events(&mut ev_rx);
        assert!(
            events.iter().any(|e| matches!(
                e,
                TalkEvent::Announced { text, .. } if text.contains("Just to confirm: approve")
            )),
            "expected repeat-back confirmation prompt: {events:?}"
        );
        assert!(
            !app_task.is_finished(),
            "must not approve before confirmation"
        );
        let st = actor.ask(TalkStatus).await.unwrap();
        assert_eq!(st.active.as_ref().map(|a| a.state), Some(State::Listening));

        // Second "yes" confirms and resolves Decision::Allow.
        actor
            .ask(TestSpeak {
                utterance: 2,
                text: "yes".into(),
            })
            .await
            .unwrap();
        let decision = tokio::time::timeout(Duration::from_secs(2), app_task)
            .await
            .expect("approval should resolve")
            .unwrap();
        assert_eq!(decision.decision, tools::Decision::Allow);
        let events = drain_events(&mut ev_rx);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, TalkEvent::Announced { text, .. } if text == "Approved.")),
            "expected Approved. announcement: {events:?}"
        );
        actor.ask(StopTalk { id }).await.unwrap();

        // --- 3. Approval flow: clear "no" denies without requiring confirmation ---
        let (actor, id, session, _cancel, mut ev_rx) =
            spawn_live_for_test(Sink::Client, Duration::from_secs(5)).await;
        let app_actor_bg = approval_actor.clone();
        let app_task = tokio::spawn(async move {
            app_actor_bg
                .ask(tools::approval::RequestApproval {
                    session,
                    tool: "shell".into(),
                    args: serde_json::json!({"command": "rm -rf /tmp/foo"}),
                    risk: tools::Risk::Destructive,
                    call_id: None,
                    always_ask: None,
                    secret_reads: Vec::new(),
                    root_session: None,
                })
                .await
                .unwrap()
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let pending_apps = approval_actor.ask(tools::PendingApprovals).await.unwrap();
        let app_id = pending_apps
            .iter()
            .find(|a| a.session == session)
            .unwrap()
            .id;
        actor
            .ask(TestOpenWith(TalkOpenWith::NeedsYou {
                attention: format!("approval:{}", app_id.0),
            }))
            .await
            .unwrap();
        let _ = drain_events(&mut ev_rx);

        actor
            .ask(TestSpeak {
                utterance: 1,
                text: "no, don't run that".into(),
            })
            .await
            .unwrap();
        let decision = tokio::time::timeout(Duration::from_secs(2), app_task)
            .await
            .expect("approval should resolve on deny")
            .unwrap();
        assert_eq!(decision.decision, tools::Decision::Deny);
        actor.ask(StopTalk { id }).await.unwrap();
    }

    /// Talk mode is per session: the live session's `StatusChanged` is spoken (and
    /// announced) at once, its title never; another session's is not.
    #[tokio::test]
    async fn status_of_the_talk_session_is_spoken_and_no_other() {
        let (actor, _id, session, cancel, mut ev_rx) =
            spawn_live_for_test(Sink::Device, Duration::from_millis(200)).await;
        actor
            .tell(AgentEvent::TurnStarted {
                session,
                turn: runtime::TurnId::new(),
                text: String::new(),
                model: "m".into(),
                turn_seq: 7,
                channel: None,
            })
            .await
            .unwrap();
        let status = |session| AgentEvent::StatusChanged {
            session,
            status: "Checking the build".into(),
            title: Some("Ship the release build".into()),
        };
        actor.tell(status(SessionId::new())).await.unwrap();
        actor.tell(status(session)).await.unwrap();
        let said = tokio::time::timeout(Duration::from_millis(300), async {
            loop {
                if let Some(TalkEvent::Announced { text, .. }) = ev_rx.recv().await {
                    break text;
                }
            }
        })
        .await
        .expect("the talk session's status is announced");
        assert_eq!(said, "Checking the build.");
        tokio::time::sleep(Duration::from_millis(50)).await;
        while let Ok(ev) = ev_rx.try_recv() {
            assert!(!matches!(ev, TalkEvent::Announced { .. }), "{ev:?}");
        }
        cancel.store(true, Ordering::Relaxed);
    }

    #[tokio::test]
    async fn surface_error_input_injected_speaks_no_json_or_omitted_notice() {
        let broken_fence = "```json-render\n{\"root\":\"s\",\"elements\":{\"s\":{\"type\":\"Sequence\",\"props\":{\"steps\":[{\"from\":\"a\",\"to\":\"b\",\"label\":\"one\",\"note\":\"Note one.\"},{\"from\":\"b\",\"to\":\"c\",\"label\":\"two\",\"note\":\"Note two.\"},{\"from\":\"c\",\"to\":\"a\",\"label\":\"three\",\"note\":\"Note three.\"}]}}}}\n```";
        let fixed_fence = "```json-render\n{\"root\":\"s\",\"elements\":{\"s\":{\"type\":\"Sequence\",\"props\":{\"steps\":[{\"from\":\"a\",\"to\":\"b\",\"label\":\"one\",\"note\":\"Note one.\"},{\"from\":\"b\",\"to\":\"c\",\"label\":\"two\",\"note\":\"Note two.\"},{\"from\":\"c\",\"to\":\"a\",\"label\":\"three\"}]}}}}\n```";

        for (label, reply1, expected) in [
            (
                "ends_with_prose",
                format!("First sentence. Second sentence.\n\n{broken_fence}\n\nLet me know."),
                vec!["First sentence.", "Second sentence.", "Let me know."],
            ),
            (
                "ends_with_fence",
                format!("First sentence. Second sentence.\n\n{broken_fence}"),
                vec!["First sentence.", "Second sentence."],
            ),
        ] {
            let (actor, id, session, cancel, _ev_rx) =
                spawn_live_for_test(Sink::Device, Duration::from_secs(5)).await;
            let turn = runtime::TurnId::new();
            actor
                .tell(AgentEvent::TurnStarted {
                    session,
                    turn,
                    text: String::new(),
                    model: "m".into(),
                    turn_seq: 7,
                    channel: None,
                })
                .await
                .unwrap();
            actor
                .tell(AgentEvent::TextDelta {
                    session,
                    turn,
                    text: reply1.into(),
                })
                .await
                .unwrap();
            actor
                .tell(AgentEvent::InputInjected {
                    session,
                    id: runtime::InputId::new(),
                    turn,
                })
                .await
                .unwrap();
            for chunk in fixed_fence.as_bytes().chunks(11) {
                let s = std::str::from_utf8(chunk).unwrap().to_owned();
                actor
                    .tell(AgentEvent::TextDelta {
                        session,
                        turn,
                        text: s.into(),
                    })
                    .await
                    .unwrap();
            }
            actor
                .tell(AgentEvent::TurnFinished {
                    session,
                    turn,
                    stop_reason: "end_turn".into(),
                    usage: Default::default(),
                    context: 0,
                })
                .await
                .unwrap();
            let sentences = actor.ask(TestLedgerSentences).await.unwrap();
            assert_eq!(
                sentences, expected,
                "{label}: spoken sentences should contain only prose"
            );
            cancel.store(true, Ordering::Relaxed);
            actor.ask(StopTalk { id }).await.unwrap();
        }
    }

    #[tokio::test]
    async fn watch_live_talk_tracks_active_call_across_device_and_client_sinks() {
        for sink in [Sink::Client, Sink::Device] {
            let (actor, id, session, cancel, _ev_rx) =
                spawn_live_for_test(sink, Duration::from_secs(5)).await;
            let rx = actor.ask(WatchLiveTalk).await.unwrap();

            // Active call on either Sink::Client (iOS CallKit / phone / relay-peer) or
            // Sink::Device (desktop talk mode) reports `Some(session)`.
            let snap = rx.borrow().clone();
            assert_eq!(active_call_session(snap.as_ref()), Some(session));
            assert_eq!(
                active_call_session(actor.ask(LiveTalk).await.unwrap().as_ref()),
                Some(session)
            );

            // Stopping the call clears the watch immediately (even before Progress::Finished).
            actor.ask(StopTalk { id }).await.unwrap();
            assert_eq!(active_call_session(rx.borrow().as_ref()), None);
            assert_eq!(actor.ask(LiveTalk).await.unwrap(), None);

            cancel.store(true, Ordering::Relaxed);
        }
    }

    #[tokio::test]
    async fn starting_or_idle_call_does_not_count_as_active() {
        // Fresh Talk actor before any StartTalk connects: not active.
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let actor = Talk::spawn(Talk::new(rt, TalkConfig::default()));
        let rx = actor.ask(WatchLiveTalk).await.unwrap();
        assert_eq!(active_call_session(rx.borrow().as_ref()), None);

        // Failed StartTalk (voice disabled / not yet connected) leaves watch at None.
        let session = SessionId::new();
        let err = actor
            .ask(StartTalk {
                session,
                sink: Sink::Client,
                sample_rate: Some(16_000),
                open_with: None,
                responder: None,
            })
            .await;
        assert!(err.is_err());
        assert_eq!(active_call_session(rx.borrow().as_ref()), None);

        // State::Idle (starting / not yet listening) does NOT count as active;
        // every connected state (Listening/Thinking/Working/Speaking/Holding/Interrupted) DOES.
        let make = |state| Active {
            id: TalkId::new(),
            session,
            state,
            aec: Aec::None,
        };
        assert_eq!(active_call_session(Some(&make(State::Idle))), None);
        for state in [
            State::Listening,
            State::Thinking,
            State::Working,
            State::Speaking,
            State::Holding,
            State::Interrupted,
        ] {
            assert_eq!(
                active_call_session(Some(&make(state))),
                Some(session),
                "state {state:?} must count as an active call"
            );
        }
    }

    // ---- 248 responder mode -------------------------------------------------------------

    /// The briefing as a script: replies to `start`/`next`/`answer` in order, `state` for
    /// attaching, every call recorded.
    #[derive(Default)]
    struct FakeBriefing {
        calls: std::sync::Mutex<Vec<String>>,
        steps: std::sync::Mutex<std::collections::VecDeque<BriefingStep>>,
        state: std::sync::Mutex<Option<briefing::BriefingState>>,
    }

    impl FakeBriefing {
        fn new(steps: Vec<BriefingStep>) -> Arc<Self> {
            Arc::new(Self {
                steps: std::sync::Mutex::new(steps.into()),
                ..Self::default()
            })
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        fn reply(&self, call: String) -> Result<BriefingStep, String> {
            self.calls.lock().unwrap().push(call.clone());
            self.steps
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| format!("unscripted {call}"))
        }
    }

    #[async_trait::async_trait]
    impl BriefingPort for FakeBriefing {
        async fn start(&self, s: BriefingStart) -> Result<BriefingStep, String> {
            let surface = serde_json::to_value(s.surface).unwrap();
            self.reply(format!(
                "start {} aec={:?} talk={}",
                surface.as_str().unwrap(),
                s.aec,
                s.talk.is_some()
            ))
        }
        async fn next(&self, id: &BriefingId) -> Result<BriefingStep, String> {
            self.reply(format!("next {id}"))
        }
        async fn answer(&self, a: BriefingAnswer) -> Result<BriefingStep, String> {
            let source = serde_json::to_value(a.source).unwrap();
            self.reply(format!(
                "answer {} {:?}",
                source.as_str().unwrap(),
                a.transcript
            ))
        }
        async fn stop(&self, id: &BriefingId) -> Result<briefing::BriefingState, String> {
            self.calls.lock().unwrap().push(format!("stop {id}"));
            Ok(bstate(BriefingStatus::Paused, Vec::new()))
        }
        async fn state(&self, id: &BriefingId) -> Result<Option<briefing::BriefingState>, String> {
            self.calls.lock().unwrap().push(format!("state {id}"));
            Ok(self.state.lock().unwrap().clone())
        }
        async fn heard(&self, id: &BriefingId, seq: u32) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("heard {id} {seq}"));
            Ok(())
        }
    }

    /// An utterance as the engine builds it: one `BriefingSentence` per sentence of `text`.
    fn butt(seq: u32, text: &str, expects_answer: bool) -> briefing::BriefingUtterance {
        briefing::BriefingUtterance {
            seq,
            kind: briefing::UtteranceKind::Item,
            item: None,
            sentences: policy::sentences(text)
                .into_iter()
                .map(|text| briefing::BriefingSentence {
                    text,
                    refs: Vec::new(),
                    item: None,
                })
                .collect(),
            earcon: None,
            expects_answer,
            labels: Vec::new(),
            words: 0,
            polished: false,
        }
    }

    fn bstate(
        status: BriefingStatus,
        said: Vec<briefing::BriefingUtterance>,
    ) -> briefing::BriefingState {
        briefing::BriefingState {
            id: BriefingId("brf_1".into()),
            surface: BriefingSurface::Desktop,
            status,
            started_ms: 0,
            cursor: 0,
            items: Vec::new(),
            said,
            heard: Vec::new(),
            undo_until_ms: None,
            recap: None,
            push_to_talk: false,
        }
    }

    fn bstep(status: BriefingStatus, say: Vec<briefing::BriefingUtterance>) -> BriefingStep {
        BriefingStep {
            state: bstate(status, say.clone()),
            say,
            list: Vec::new(),
        }
    }

    struct TestResponder;
    impl Message<TestResponder> for Talk {
        type Reply = Option<String>;
        async fn handle(
            &mut self,
            _: TestResponder,
            _: &mut Context<Self, Self::Reply>,
        ) -> Option<String> {
            self.active
                .as_ref()?
                .responder
                .as_ref()
                .map(|r| r.id.0.clone())
        }
    }

    fn announced(events: &[TalkEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                TalkEvent::Announced { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// Contract §7: "brief me" in a talk starts a briefing (not a model turn), and from then
    /// on each turn end is a `briefing::Answer` whose `say` Talk speaks, in order.
    #[tokio::test]
    async fn brief_me_switches_the_talk_to_the_briefing_and_turns_become_answers() {
        let port = FakeBriefing::new(vec![
            bstep(
                BriefingStatus::Running,
                vec![butt(0, "Two things are stopped on you.", true)],
            ),
            bstep(
                BriefingStatus::Running,
                vec![
                    butt(1, "Allowed.", false),
                    butt(
                        2,
                        "Release captain wants to push the tag. Allow or deny?",
                        true,
                    ),
                ],
            ),
        ]);
        let (actor, id, _session, _cancel, mut ev_rx) =
            spawn_live_with(Sink::Device, Duration::from_secs(5), port.clone()).await;

        actor
            .ask(TestSpeak {
                utterance: 0,
                text: "Brief me.".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            port.calls(),
            vec!["start desktop aec=Some(false) talk=true"]
        );
        let events = drain_events(&mut ev_rx);
        assert!(
            events.iter().any(
                |e| matches!(e, TalkEvent::Submitted { text, .. } if text.ends_with("Brief me."))
            ),
            "{events:?}"
        );
        assert_eq!(announced(&events), vec!["Two things are stopped on you."]);
        assert_eq!(
            actor.ask(TestResponder).await.unwrap().as_deref(),
            Some("brf_1")
        );

        actor
            .ask(TestSpeak {
                utterance: 1,
                text: "allow".into(),
            })
            .await
            .unwrap();
        assert_eq!(port.calls()[1..], ["answer voice \"allow\""]);
        assert_eq!(
            announced(&drain_events(&mut ev_rx)),
            vec![
                "Allowed.",
                "Release captain wants to push the tag.",
                "Allow or deny?"
            ]
        );
        let st = actor.ask(TalkStatus).await.unwrap();
        assert_eq!(st.active.map(|a| a.state), Some(State::Listening));
        actor.ask(StopTalk { id }).await.unwrap();
    }

    /// An empty `say` while running, and a played utterance that asks nothing, both ask `Next`.
    #[tokio::test]
    async fn an_idle_briefing_asks_next() {
        let port = FakeBriefing::new(vec![
            bstep(BriefingStatus::Running, vec![butt(0, "One thing.", true)]),
            bstep(BriefingStatus::Running, Vec::new()),
            bstep(
                BriefingStatus::Running,
                vec![butt(2, "Later, tomorrow.", false)],
            ),
            bstep(
                BriefingStatus::Running,
                vec![butt(
                    3,
                    "Migration writer asks which branch. Main or dev?",
                    true,
                )],
            ),
        ]);
        let (actor, id, _session, _cancel, mut ev_rx) =
            spawn_live_with(Sink::Device, Duration::from_secs(5), port.clone()).await;
        for (u, text) in [(0, "brief me"), (1, "later")] {
            actor
                .ask(TestSpeak {
                    utterance: u,
                    text: text.into(),
                })
                .await
                .unwrap();
        }
        assert_eq!(
            port.calls()[1..],
            ["answer voice \"later\"", "next brf_1", "next brf_1"]
        );
        let said = announced(&drain_events(&mut ev_rx));
        assert_eq!(
            said[1..],
            [
                "Later, tomorrow.",
                "Migration writer asks which branch.",
                "Main or dev?"
            ]
        );
        actor.ask(StopTalk { id }).await.unwrap();
    }

    /// "stop" hands the talk back to its session even when the briefing heard something
    /// else; the session's turns are no longer answers.
    #[tokio::test]
    async fn stop_pauses_the_briefing_and_hands_the_talk_back() {
        let port = FakeBriefing::new(vec![
            bstep(BriefingStatus::Running, vec![butt(0, "One thing.", true)]),
            bstep(BriefingStatus::Running, vec![butt(1, "Sorry?", true)]),
        ]);
        let (actor, id, _session, _cancel, _ev_rx) =
            spawn_live_with(Sink::Device, Duration::from_secs(5), port.clone()).await;
        for (u, text) in [(0, "brief me"), (1, "Stop.")] {
            actor
                .ask(TestSpeak {
                    utterance: u,
                    text: text.into(),
                })
                .await
                .unwrap();
        }
        assert_eq!(port.calls()[1..], ["answer voice \"Stop.\"", "stop brf_1"]);
        assert_eq!(actor.ask(TestResponder).await.unwrap(), None);
        actor
            .ask(TestSpeak {
                utterance: 2,
                text: "what's the weather".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            port.calls().len(),
            3,
            "a session turn is not a briefing answer"
        );
        actor.ask(StopTalk { id }).await.unwrap();
    }

    /// §5.7: no echo cancellation → push-to-talk. Attaching speaks what the briefing said;
    /// the mic is heard only while the voice key is held.
    #[tokio::test]
    async fn a_briefing_without_echo_cancellation_is_push_to_talk() {
        let port = FakeBriefing::new(Vec::new());
        *port.state.lock().unwrap() = Some(bstate(
            BriefingStatus::Running,
            vec![butt(
                0,
                "Build fixer wants to delete the target folder. Allow or deny?",
                true,
            )],
        ));
        let (actor, id, _session, _cancel, mut ev_rx) =
            spawn_live_with(Sink::Device, Duration::from_secs(5), port.clone()).await;
        actor
            .ask(SetResponder {
                id,
                responder: Some(TalkResponder::Briefing { id: "brf_1".into() }),
            })
            .await
            .unwrap();
        assert_eq!(port.calls(), vec!["state brf_1"]);
        assert_eq!(
            announced(&drain_events(&mut ev_rx)),
            vec![
                "Build fixer wants to delete the target folder.",
                "Allow or deny?"
            ]
        );

        let speak = |utterance: u32| {
            let actor = actor.clone();
            async move {
                for progress in [
                    Progress::Onset,
                    Progress::Text {
                        utterance,
                        text: "allow".into(),
                        is_final: true,
                    },
                    Progress::Close,
                ] {
                    actor.ask(Report { id, progress }).await.unwrap();
                }
            }
        };
        let heard =
            |events: &[TalkEvent]| events.iter().any(|e| matches!(e, TalkEvent::Heard { .. }));
        speak(0).await;
        assert!(
            !heard(&drain_events(&mut ev_rx)),
            "key up: the mic is not heard"
        );
        actor.ask(PushToTalk { id, down: true }).await.unwrap();
        speak(1).await;
        assert!(heard(&drain_events(&mut ev_rx)), "key held: heard");
        actor.ask(StopTalk { id }).await.unwrap();
    }

    fn bevent(event: BriefingEventKind, surface: BriefingSurface) -> BriefingEvent {
        BriefingEvent {
            briefing: BriefingId("brf_1".into()),
            surface,
            event,
        }
    }

    /// An answer from a screen (the panel's chip, the phone's skip / yes / no) goes
    /// straight to the engine; the attached talk follows its events and speaks the reply — once,
    /// however many events the answer raised — exactly as if it had been said.
    #[tokio::test]
    async fn a_screen_answer_is_spoken_by_the_attached_talk() {
        let item = butt(
            0,
            "Build fixer wants to delete the target folder. Allow or deny?",
            true,
        );
        let port = FakeBriefing::new(Vec::new());
        *port.state.lock().unwrap() = Some(bstate(BriefingStatus::Running, vec![item.clone()]));
        let (actor, id, _session, _cancel, mut ev_rx) =
            spawn_live_with(Sink::Client, Duration::from_secs(5), port.clone()).await;
        actor
            .ask(SetResponder {
                id,
                responder: Some(TalkResponder::Briefing { id: "brf_1".into() }),
            })
            .await
            .unwrap();
        drain_events(&mut ev_rx);

        // The panel's "allow" chip: briefing_answer{source: button} — Talk sent nothing.
        let mut after = bstate(
            BriefingStatus::Running,
            vec![
                item,
                butt(1, "Allowed.", false),
                butt(
                    2,
                    "Release captain wants to push the tag. Allow or deny?",
                    true,
                ),
            ],
        );
        after.heard.push(briefing::BriefingHeard {
            after_seq: 0,
            transcript: "allow".into(),
            answer: None,
            outcome: briefing::AnswerOutcome::Acted {
                action: "allow".into(),
                undo_until_ms: 5_000,
            },
            at_ms: 0,
        });
        *port.state.lock().unwrap() = Some(after.clone());
        for u in &after.said[1..] {
            actor
                .ask(bevent(
                    BriefingEventKind::Said {
                        utterance: u.clone(),
                    },
                    BriefingSurface::Phone,
                ))
                .await
                .unwrap();
        }
        actor
            .ask(bevent(
                BriefingEventKind::Answered {
                    heard: after.heard[0].clone(),
                },
                BriefingSurface::Phone,
            ))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            announced(&drain_events(&mut ev_rx)),
            vec![
                "Allowed.",
                "Release captain wants to push the tag.",
                "Allow or deny?"
            ]
        );
        assert_eq!(
            actor.ask(TestResponder).await.unwrap().as_deref(),
            Some("brf_1")
        );
        actor.ask(StopTalk { id }).await.unwrap();
    }

    /// Pausing on a screen takes the talk off the briefing (what played is cut);
    /// resuming it on this talk's surface re-attaches it and Talk says "Picking up"; a resume on
    /// another surface does not.
    #[tokio::test]
    async fn a_screen_pause_leaves_the_briefing_and_a_resume_here_picks_it_up() {
        let item = butt(
            0,
            "Build fixer wants to delete the target folder. Allow or deny?",
            true,
        );
        let port = FakeBriefing::new(Vec::new());
        *port.state.lock().unwrap() = Some(bstate(BriefingStatus::Running, vec![item.clone()]));
        let (actor, id, _session, _cancel, mut ev_rx) =
            spawn_live_with(Sink::Device, Duration::from_secs(5), port.clone()).await;
        actor
            .ask(SetResponder {
                id,
                responder: Some(TalkResponder::Briefing { id: "brf_1".into() }),
            })
            .await
            .unwrap();

        *port.state.lock().unwrap() = Some(bstate(BriefingStatus::Paused, vec![item.clone()]));
        actor
            .ask(bevent(BriefingEventKind::Paused, BriefingSurface::Desktop))
            .await
            .unwrap();
        assert_eq!(
            actor.ask(TestResponder).await.unwrap(),
            None,
            "paused: back to the session"
        );
        drain_events(&mut ev_rx);

        *port.state.lock().unwrap() = Some(bstate(
            BriefingStatus::Running,
            vec![
                item,
                butt(1, "Picking up — one left.", false),
                butt(
                    2,
                    "Build fixer wants to delete the target folder. Allow or deny?",
                    true,
                ),
            ],
        ));
        actor
            .ask(bevent(
                BriefingEventKind::Resumed,
                BriefingSurface::Telegram,
            ))
            .await
            .unwrap();
        assert_eq!(
            actor.ask(TestResponder).await.unwrap(),
            None,
            "resumed on Telegram: not ours"
        );
        actor
            .ask(bevent(BriefingEventKind::Resumed, BriefingSurface::Desktop))
            .await
            .unwrap();
        assert_eq!(
            actor.ask(TestResponder).await.unwrap().as_deref(),
            Some("brf_1")
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            announced(&drain_events(&mut ev_rx)).contains(&"Picking up — one left.".to_owned()),
            "resumed here: Talk speaks it"
        );
        actor.ask(StopTalk { id }).await.unwrap();
    }

    #[test]
    fn start_talk_takes_an_optional_responder() {
        let s: StartTalk = serde_json::from_str(&format!(
            r#"{{"session":"{}","sink":"device","sample_rate":null,"responder":{{"kind":"briefing","id":"brf_1"}}}}"#,
            SessionId::new()
        ))
        .unwrap();
        assert_eq!(
            s.responder,
            Some(TalkResponder::Briefing { id: "brf_1".into() })
        );
    }
}
