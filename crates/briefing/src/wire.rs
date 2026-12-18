//! Wire types of the briefing (248 contract §2, §5). Names are binding; additions are
//! `#[serde(default)]` and recorded in the contract's as-built section.

use roster::attention::AttentionLane;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `"brf_<uuid v7 simple>"` — time-ordered like a ULID.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct BriefingId(pub String);

impl BriefingId {
    /// A fresh, time-ordered id.
    #[must_use]
    pub fn new() -> Self {
        Self(format!("brf_{}", uuid::Uuid::now_v7().simple()))
    }
}

impl Default for BriefingId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for BriefingId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where the briefing is heard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BriefingSurface {
    /// Desktop panel (Talk responder mode).
    Desktop,
    /// The phone briefing screen / CallKit call.
    Phone,
    /// Telegram voice note + numbered list.
    Telegram,
    /// Signal.
    Signal,
    /// WhatsApp.
    Whatsapp,
    /// Slack.
    Slack,
    /// Tests and scripted proofs.
    Test,
}

/// What an utterance is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum UtteranceKind {
    /// The opening count and shape of the queue.
    Overview,
    /// One item.
    Item,
    /// "Tell me more" detail.
    More,
    /// "… — allow, right?" before a destructive / low-confidence action.
    ReadBack,
    /// Earcon + ≤ 3 words after an action.
    Confirm,
    /// "That's everything stopped on you …"
    Boundary,
    /// The closing counts.
    Recap,
    /// "New: …" or another out-of-band notice.
    Notice,
}

/// Short tone a surface may play before a `Confirm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Earcon {
    /// The action went through.
    Done,
    /// A deny / decline went through.
    Declined,
    /// The action failed.
    Error,
}

/// One spoken sentence and where every word of it came from (§5.5 traceability).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingSentence {
    /// Already redacted; what TTS says.
    pub text: String,
    /// `"<item_id>.<field>"`, e.g. `"approval:42.asker.role"`.
    pub refs: Vec<String>,
    /// The item this sentence is about.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub item: Option<String>,
}

/// One thing to say, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingUtterance {
    /// Per briefing, monotonic.
    pub seq: u32,
    /// What it is.
    pub kind: UtteranceKind,
    /// The item it is about.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub item: Option<String>,
    /// Sentences, in order.
    pub sentences: Vec<BriefingSentence>,
    /// Tone to play first.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub earcon: Option<Earcon>,
    /// The surface should listen after it.
    pub expects_answer: bool,
    /// Answer chips for the screen / channel buttons.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Word count over all sentences.
    pub words: u32,
    /// `true` only if a polish pass was accepted.
    #[serde(default)]
    pub polished: bool,
}

/// Channel surfaces get the whole queue as a numbered list next to the overview voice note.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingListEntry {
    /// 1-based number the owner answers with.
    pub n: u32,
    /// `AttentionItem.id`.
    pub item: String,
    /// One line about it.
    pub line: String,
    /// Its answer labels.
    pub labels: Vec<String>,
}

/// How an answer arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AnswerSource {
    /// Speech-to-text.
    Voice,
    /// Typed.
    Text,
    /// A chip / inline button; `label` is set and skips the classifier.
    Button,
}

/// The owner's answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingAnswer {
    /// The briefing.
    pub briefing: BriefingId,
    /// What was said or typed.
    pub transcript: String,
    /// How it arrived.
    pub source: AnswerSource,
    /// Channels: the numbered item a clause answers; `None` = current.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub item: Option<String>,
    /// Button: the pressed label; skips the classifier.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub label: Option<String>,
}

/// What the classifier made of an answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MappedAnswer {
    /// An item label (an `ItemOutcome.label`) or a fixed one (§5).
    pub label: String,
    /// `ItemOutcome.action` when an item label won.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub action: Option<String>,
    /// The decision model's raw margin.
    pub confidence: f32,
    /// "Answer plus a note": the full transcript.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub note: Option<String>,
    /// `"decision:<checkpoint>"` | `"keywords"` | `"button"`.
    pub classifier: String,
}

/// What happened to an answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnswerOutcome {
    /// Held for the undo window, then committed.
    Acted {
        /// `ItemOutcome.action` (or `snooze:<preset>`).
        action: String,
        /// Undo is possible until this wall-clock ms.
        undo_until_ms: u64,
    },
    /// Waiting for yes/no.
    ReadBack,
    /// Talk to it / answer plus a note.
    Forwarded {
        /// The session the owner turn went to.
        session: String,
    },
    /// Skip / later / more / repeat / go back.
    Moved,
    /// The held action was reverted.
    Undone {
        /// The reverted action.
        action: String,
    },
    /// Stop → paused.
    Paused,
    /// `"echo"` | `"empty"` | `"no_current_item"`.
    Ignored {
        /// Why.
        reason: String,
    },
    /// Secret, hand-off, MFA/human-only, always-allow, two misses.
    NeedsScreen {
        /// Why.
        reason: String,
    },
    /// The action path failed.
    Failed {
        /// Its error.
        error: String,
    },
}

/// Where a briefing is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BriefingStatus {
    /// Walking the queue.
    Running,
    /// A read-back waits for yes/no.
    AwaitingReadBack,
    /// Stopped; resumable for `briefing.resume_ms`.
    Paused,
    /// Finished.
    Done,
}

/// One item's state within a briefing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ItemBriefState {
    /// Not reached yet.
    Pending,
    /// Being briefed.
    Current,
    /// An action ran (or is held).
    Acted,
    /// Skipped.
    Skipped,
    /// Snoozed.
    Later,
    /// Sent to the asking session.
    Forwarded,
    /// Never by voice.
    NeedsScreen,
    /// Resolved on another surface while the briefing ran.
    AnsweredElsewhere,
    /// The action path failed.
    Failed,
}

/// One item of the briefing queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingItem {
    /// `AttentionItem.id`.
    pub item: String,
    /// Its lane at snapshot time.
    pub lane: AttentionLane,
    /// Its state in this briefing.
    pub state: ItemBriefState,
    /// The action taken, if any.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub action: Option<String>,
}

/// The closing counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingRecap {
    /// Items acted on.
    pub acted: u32,
    /// Items forwarded to their session.
    pub forwarded: u32,
    /// Items snoozed.
    pub later: u32,
    /// Items skipped.
    pub skipped: u32,
    /// Items that need the screen.
    pub needs_screen: u32,
    /// Items resolved elsewhere meanwhile.
    pub answered_elsewhere: u32,
    /// Items whose action failed.
    pub failed: u32,
    /// The spoken recap.
    pub text: String,
}

/// One answer: transcript + mapping + outcome, with the seq it followed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingHeard {
    /// The utterance seq it answered.
    pub after_seq: u32,
    /// What was heard (redacted).
    pub transcript: String,
    /// The mapping, when the classifier ran.
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub answer: Option<MappedAnswer>,
    /// What happened.
    pub outcome: AnswerOutcome,
    /// When.
    pub at_ms: u64,
}

/// The whole briefing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingState {
    /// Its id.
    pub id: BriefingId,
    /// Where it is heard.
    pub surface: BriefingSurface,
    /// Where it is.
    pub status: BriefingStatus,
    /// Wall-clock start.
    pub started_ms: u64,
    /// Index into `items`.
    pub cursor: u32,
    /// The queue.
    pub items: Vec<BriefingItem>,
    /// Everything spoken so far, in order (the transcript panel).
    pub said: Vec<BriefingUtterance>,
    /// Every answer.
    pub heard: Vec<BriefingHeard>,
    /// A held action can be undone until this ms.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub undo_until_ms: Option<u64>,
    /// Set once done.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub recap: Option<BriefingRecap>,
    /// `true` when the surface reported no echo cancellation (§5.7).
    pub push_to_talk: bool,
}

/// What every call returns: the new state and what to say now, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingStep {
    /// The new state.
    pub state: BriefingState,
    /// What to say now, in order.
    pub say: Vec<BriefingUtterance>,
    /// Channel surfaces: the numbered queue (with the overview).
    #[serde(default)]
    pub list: Vec<BriefingListEntry>,
}

const fn yes() -> bool {
    true
}

/// `briefing_start` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingStart {
    /// Where it is heard.
    pub surface: BriefingSurface,
    /// Resume a paused briefing < `briefing.resume_ms` old.
    #[serde(default = "yes")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub resume: bool,
    /// `None` = config.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub skip_overview: Option<bool>,
    /// Surface reports echo cancellation; `false` → push-to-talk.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub aec: Option<bool>,
    /// The `TalkId` driving it, if any.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub talk: Option<String>,
}

/// One row of the briefing log (store + `briefing_log`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BriefingLogRow {
    /// Utterance seq.
    pub seq: u32,
    /// The item it is about.
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub item: Option<String>,
    /// The sentence (redacted).
    pub text: String,
    /// Its refs.
    pub refs: Vec<String>,
    /// The polish model, when one ran.
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub model: Option<String>,
    /// `"template"` | `"accepted"` | `"rejected:<reason>"`.
    pub validator: String,
    /// When.
    pub at_ms: u64,
}

/// What happened, for a second screen (contract §5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BriefingEventKind {
    /// A briefing started.
    Started,
    /// Something was said.
    Said {
        /// It.
        utterance: BriefingUtterance,
    },
    /// An answer was handled.
    Answered {
        /// It.
        heard: BriefingHeard,
    },
    /// A held action was reverted.
    Undone {
        /// The action.
        action: String,
    },
    /// Stopped (resumable).
    Paused,
    /// Picked up again.
    Resumed,
    /// Finished.
    Ended {
        /// The counts.
        recap: BriefingRecap,
    },
}

/// `WireEvent` `briefing.events` (`"type": "BriefingEvent"` like every bus event).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = ::wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct BriefingEvent {
    /// The briefing.
    pub briefing: BriefingId,
    /// Its surface.
    pub surface: BriefingSurface,
    /// What happened.
    pub event: BriefingEventKind,
}

impl wire::WireEvent for BriefingEvent {
    const TOPIC: &'static str = "briefing.events";
    /// Transcripts of the owner's answers: never shown to external plugins.
    const EXPOSURE: wire::Exposure = wire::Exposure::Private;
}
