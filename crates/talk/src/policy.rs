//! The talk's decisions as a pure function of what happened (76 §4.2,
//! §4.4–§4.8, §0.9): the state machine, the turn policy, the barge-in
//! classifier and the heard-prefix ledger. No clocks, no actors, no devices —
//! the actor feeds [`Policy::step`] every input with the time it arrived and
//! carries out the [`Action`]s it returns, in order.

use std::time::{Duration, Instant};

use voice::SpeechId;
use voice::out::Played;

use crate::{ResumeReason, Sink, State, TalkConfig};

/// One Opus/Mimi packet on the client sink: 80 ms = 1920 samples at `voice::out::RATE` (24 kHz).
const CLIENT_PACKET_SAMPLES: u64 = 1920;
/// Duration of one client-sink packet in milliseconds (80 ms).
const CLIENT_PACKET_MS: u64 = CLIENT_PACKET_SAMPLES * 1000 / voice::out::RATE as u64;
/// Grace added to a sentence's audio duration on the client sink before assuming
/// a lost `played_seq` report so the talk cannot wedge in `Speaking`.
const PLAYBACK_TIMEOUT_GRACE: Duration = Duration::from_secs(2);
/// Client sink: window after a sentence is confirmed played during which late
/// room echo of that sentence is still rejected.
const ECHO_TAIL: Duration = Duration::from_millis(1500);
/// Bounded grace after `EndOfTurn` when a committed, closed barge-in candidate
/// still holds only a partial transcript, waiting for its STT final before
/// falling back to the partial.
///
/// Justified from the STT finalization path: streaming Nemotron runs two 560 ms
/// windows on `Gate::Close` (tail + zero lookahead flush; `voice::stt::WINDOW`
/// in `crates/voice/src/stt.rs` and `Utterer::finish` in `crates/voice/src/live.rs`),
/// dictation notes the flush may take ~1 s (`crates/voice/src/dictation.rs:1428`),
/// and client mic audio adds 100 ms batching (`docs/design/76-talk.md`). With
/// `end_of_turn_ms` (700 ms default) already elapsed before the grace starts,
/// 1 000 ms gives ~1.7 s total post-commit budget — enough for a late final while
/// staying well below `voice::mlx::deadline_for` (2.5 s+) when a final is lost.
const LATE_FINAL_GRACE: Duration = Duration::from_millis(1_000);
/// Maximum VAD gate-open span (`Gate::MAX_OPEN` = 937 × 16 ms = 14 992 ms,
/// `crates/voice/src/vad.rs`).
const VAD_MAX_OPEN: Duration =
    Duration::from_millis((voice::vad::Gate::MAX_OPEN * voice::vad::FRAME * 1000 / 16_000) as u64);
/// Headroom above [`VAD_MAX_OPEN`] for whole-utterance STT finalization before
/// `Close` reaches the policy: `talk` emits `Close` only after `Live::chunk`
/// returns (`crates/talk/src/lib.rs`), which runs `Utterer::finish` →
/// `voice::mlx::final_text` (`crates/voice/src/live.rs`, `crates/voice/src/mlx.rs`).
///
/// At `Gate::MAX_OPEN` plus `Gate::PREROLL` (937 + 20 = 957 frames = 15.312 s
/// of 16 kHz audio), `voice::mlx::deadline_for` (`2.5 s + 0.5 × utterance_secs`)
/// is `10 156 ms`. `10 500 ms` covers the full MLX deadline plus the two
/// streaming flush windows run before `final_text`, so a forced `Close` arrives
/// before the cap while a wedged stream (no `Close`, frames stopped) still
/// submits at a bounded deadline (~25.5 s from onset).
const OPEN_GATE_FINISH_SLACK: Duration = Duration::from_millis(10_500);
/// Maximum duration an open-gate hold may wait for `Close`, measured from onset:
/// [`VAD_MAX_OPEN`] (14 992 ms) + [`OPEN_GATE_FINISH_SLACK`] (10 500 ms) = 25 492 ms.
const OPEN_GATE_CAP: Duration = Duration::from_millis(
    VAD_MAX_OPEN.as_millis() as u64 + OPEN_GATE_FINISH_SLACK.as_millis() as u64,
);

/// The actor's timers; each fires as [`Input::Timer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timer {
    /// End of turn after a final (76 §4.7).
    EndOfTurn,
    /// The gate has been open `barge_in_min_ms` (stage 1).
    Hold,
    /// `talk.decide_ms` after onset without a partial (stage 2 fallback).
    Decide,
    /// Client sink: fallback deadline when no `played_seq` report arrives for
    /// a finished sentence (audio duration + [`PLAYBACK_TIMEOUT_GRACE`]).
    PlaybackTimeout,
}

/// What happened.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// The gate opened.
    Onset,
    /// The gate closed.
    Close,
    /// A text piece of utterance `utterance`.
    Text {
        /// Utterance index.
        utterance: u32,
        /// Whole utterance so far.
        text: String,
        /// The utterance closed.
        is_final: bool,
    },
    /// A timer the policy started fired.
    Timer(Timer),
    /// Agent `TextDelta`.
    Delta(String),
    /// Agent `ToolCallPending`: the prose so far is a block of its own.
    BlockEnd,
    /// Agent `TurnStarted { turn_seq }`: a turn opened on the session (ours,
    /// or typed elsewhere).
    TurnStarted(i64),
    /// Agent `TurnFinished { stop_reason }`.
    TurnFinished(String),
    /// Voice `SpeechStarted` for one of the ledger's sentences.
    SpeechStarted(SpeechId),
    /// Voice `SpeechFinished`; `done` = every sample published.
    SpeechFinished {
        /// Utterance.
        speech: SpeechId,
        /// `FinishReason::Done`.
        done: bool,
    },
    /// Voice `SpeechAudio` (client sink): a packet of `speech` was published.
    Packet {
        /// Utterance.
        speech: SpeechId,
        /// Its 80 ms frame index.
        seq: u32,
    },
    /// Client sink: the highest `seq` the client finished playing (76 §4.6).
    /// `speech: None` keeps the legacy meaning (the current utterance).
    PlayedSeq {
        /// Highest `seq` the client finished playing.
        seq: u32,
        /// The utterance `seq` belongs to, when reported by the client.
        speech: Option<SpeechId>,
    },
    /// Agent `ToolCallStarted` / `ToolCallFinished`: outstanding calls of the turn (145 §0.2).
    Tools(u32),
    /// `ApprovalRequested` on the talk's session: a one-line, pre-redacted summary (145 §0.6).
    Approval(String),
    /// Speak a one-off prompt immediately (e.g. `open_with` need opener or approval confirmation).
    ///
    /// When called from [`State::Listening`], marks the synthetic turn done and moves to
    /// [`State::Thinking`] so playback transitions `Thinking → Speaking → Listening` cleanly.
    Announce(String),
    /// Agent `StatusChanged` on the talk's session: the `set_status` line, spoken as
    /// harness speech behind the sentence playing; newest wins while one waits.
    Status(String),
}

/// What the actor does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Publish `TalkState`.
    State(State),
    /// Publish `Heard`.
    Heard {
        /// Utterance index.
        utterance: u32,
        /// Text so far.
        text: String,
        /// Closed.
        is_final: bool,
    },
    /// `Voice::Speak { queue: true }` for ledger sentence `index`; report the id with [`Policy::spoken`].
    Speak {
        /// Ledger index.
        index: usize,
        /// The sentence.
        text: String,
    },
    /// Publish `Saying`.
    Saying {
        /// Utterance.
        speech: SpeechId,
        /// Sentence.
        text: String,
    },
    /// `Agents::SendInput` with `text`; publish `Submitted`.
    Submit {
        /// Marker included.
        text: String,
        /// The marker says `interrupted`.
        interrupted: bool,
    },
    /// `Agents::Cancel { keep }`.
    Cancel(Option<String>),
    /// `Agents::TrimAssistant { turn, keep }`: the turn had already finished
    /// when the user cut in (76 §7, the post-turn case).
    Trim {
        /// Seq of the user row that opened it.
        turn: i64,
        /// The heard prefix.
        keep: String,
    },
    /// `Voice::Stop { id: None }` (client sink: publish `Flush` first).
    StopSpeech,
    /// `Voice::Pause` (device sink); report the reply with [`Policy::paused`].
    Pause,
    /// `Voice::Resume`; publish `Resumed`. `text`: the dismissed candidate's, if any.
    Resume {
        /// Why.
        reason: ResumeReason,
        /// What it said.
        text: Option<String>,
    },
    /// Publish `Holding`.
    Holding {
        /// Into the agent's speech.
        since_speech_ms: u64,
    },
    /// Stage 2 said real: fetch the player position (device sink, unless a
    /// pause already reported it) and call [`Policy::commit`].
    Commit,
    /// Publish `Interrupted`.
    Interrupted {
        /// Kept.
        heard: u32,
        /// Dropped.
        dropped: u32,
        /// The cut-in's first words.
        text: Option<String>,
    },
    /// Start (`Some(after)`) or cancel (`None`) a timer.
    Timer(Timer, Option<Duration>),
    /// The gate's speech threshold for the state just entered (76 §4.4:
    /// `talk.barge_in_vad` while `Speaking`/`Holding`, the gate's default otherwise).
    VadThreshold(f32),
    /// `Agents::Steer { delivery: Steer }` with the utterance (145 §0.2): a
    /// remark while `Working` joins the running turn.
    Steer(String),
    /// `Agents::SetTalk { live: Some(TalkLive { open, .. }) }`, on change only (145 §0.3).
    Window(bool),
    /// Publish `Announced`: a harness sentence was spoken.
    Announced(String),
}

/// Where a sentence of the agent's turn is (76 §4.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// `Speak` sent.
    Queued,
    /// `SpeechStarted`.
    Playing,
    /// `SpeechFinished { Done }`: every sample published (device: in the ring).
    Played,
    /// Never heard: stopped, errored, or cut by an interruption.
    Dropped,
}

/// One spoken sentence of the agent's turn.
#[derive(Clone, Debug, PartialEq)]
pub struct Sentence {
    /// Spoken form.
    pub text: String,
    /// Its utterance, once `Speak` replied.
    pub speech: Option<SpeechId>,
    /// Where it is.
    pub status: Status,
    /// Harness speech (145 §0.6): never part of the heard prefix or a Trim.
    pub harness: bool,
    /// Client sink: highest packet published.
    last_seq: Option<u32>,
    /// Client sink: highest `played_seq` reported explicitly for this utterance.
    remote_played_seq: Option<u32>,
    /// Client sink: client confirmed the last packet was played (or fallback timed out).
    remote_played: bool,
    /// Instant `SpeechStarted` arrived for this sentence (client-sink playback estimate).
    started_at: Option<Instant>,
    /// Instant the first `Packet` arrived for this sentence (client-sink playback estimate).
    first_packet_at: Option<Instant>,
}

impl Sentence {
    /// Still to be heard: queued, playing, or (client sink) synthesized but not yet
    /// confirmed played on the client.
    fn unheard(&self, sink: Sink) -> bool {
        match self.status {
            Status::Queued | Status::Playing => true,
            Status::Played => sink == Sink::Client && !self.remote_played,
            Status::Dropped => false,
        }
    }
}

/// The turn ledger (76 §4.6): what was generated and what was heard.
#[derive(Debug, Default)]
pub struct Ledger {
    /// In speaking order.
    pub sentences: Vec<Sentence>,
    /// Client sink: the last `played_seq` reported (used by legacy reports
    /// without `played_speech`).
    last_played_seq: Option<u32>,
    /// Client sink: the `seq` that just completed the previous sentence via
    /// `PlayedSeq`, used to ignore ambiguous repeated legacy reports.
    last_completed_seq: Option<u32>,
    /// `TurnFinished` arrived; nothing more will be enqueued.
    turn_done: bool,
    /// `TurnStarted.turn_seq` of the turn being spoken.
    turn: Option<i64>,
}

impl Ledger {
    fn index_of(&self, speech: SpeechId) -> Option<usize> {
        self.sentences.iter().position(|s| s.speech == Some(speech))
    }

    /// Anything still to be heard.
    fn busy(&self, sink: Sink) -> bool {
        self.sentences.iter().any(|s| s.unheard(sink))
    }

    /// Sentences still to be heard: the one being heard and those queued behind it.
    fn waiting(&self, sink: Sink) -> usize {
        self.sentences.iter().filter(|s| s.unheard(sink)).count()
    }

    /// Sentences the user heard in full (76 §4.6). Device: the leading run of
    /// `Played` sentences, cut at the one the player was inside when it
    /// paused or flushed (`played.id`). Client: the leading run of sentences
    /// confirmed played by `played_seq` (or fallback timeout).
    pub fn heard(&self, sink: Sink, played: Option<Played>) -> usize {
        match sink {
            Sink::Client => self
                .sentences
                .iter()
                .take_while(|s| s.status == Status::Played && s.remote_played)
                .count(),
            Sink::Device => {
                let cut = played
                    .and_then(|p| p.id)
                    .and_then(|id| self.index_of(id))
                    .unwrap_or(self.sentences.len());
                // ponytail: a sentence shorter than the ring can be `Played` (all
                // samples pushed) with the cursor still in the gap before it; the
                // Player's entry ledger would tell — expose it through `Voice` if
                // a kept prefix ever runs one sentence long.
                self.sentences[..cut]
                    .iter()
                    .take_while(|s| s.status == Status::Played)
                    .count()
            }
        }
    }

    /// Client sink: lower-bound instant sentence `idx` could have begun playing —
    /// `max(its SpeechStarted, its first Packet, the previous sentence's estimated
    /// playback end)`. A sentence with no packet sent has no playback start yet.
    /// Using the previous sentence's estimated end (`playback_start + packets × 80 ms`)
    /// rather than a `PlayedSeq` arrival timestamp keeps this bound never later than
    /// real playback even when completion reports arrive with batching or network lag.
    fn playback_start(&self, idx: usize) -> Option<Instant> {
        let mut prev_end: Option<Instant> = None;
        for (i, s) in self.sentences[..=idx].iter().enumerate() {
            let own_start = match (s.started_at, s.first_packet_at) {
                (Some(st), Some(fp)) => Some(st.max(fp)),
                _ => None,
            };
            let start = match (own_start, prev_end) {
                (Some(st), Some(pe)) => Some(st.max(pe)),
                (Some(st), None) => Some(st),
                (None, _) => None,
            };
            if i == idx {
                return start;
            }
            if let Some(st) = start {
                let packets = s.last_seq.map_or(0, |last| u64::from(last) + 1);
                let est_end = st + Duration::from_millis(packets.saturating_mul(CLIENT_PACKET_MS));
                prev_end = Some(prev_end.map_or(est_end, |pe| pe.max(est_end)));
            }
        }
        None
    }

    /// Client sink: `(heard_packets, total_packets)` for sentence `idx`.
    /// Uses `remote_played_seq + 1` only when explicitly reported for this
    /// utterance (`played_speech`), and clamps every count — reported or
    /// estimated — by elapsed time since `playback_start(idx)` at
    /// [`CLIENT_PACKET_MS`] (80 ms) per packet.
    fn client_heard_packets(&self, idx: usize, now: Option<Instant>) -> (u64, u64) {
        let Some(s) = self.sentences.get(idx) else {
            return (0, 0);
        };
        if !matches!(s.status, Status::Playing | Status::Played) {
            return (0, 0);
        }
        let Some(last) = s.last_seq else {
            return (0, 0);
        };
        let total = u64::from(last) + 1;
        let elapsed_cap = match (self.playback_start(idx), now) {
            (Some(start), Some(now)) => {
                let elapsed_ms = now.saturating_duration_since(start).as_millis() as u64;
                Some((elapsed_ms / CLIENT_PACKET_MS).min(total))
            }
            _ => None,
        };
        let heard = if let Some(seq) = s.remote_played_seq {
            let reported = (u64::from(seq) + 1).min(total);
            elapsed_cap.map_or(reported, |cap| reported.min(cap))
        } else {
            elapsed_cap.unwrap_or(0)
        };
        (heard, total)
    }

    /// Client sink: the client finished playing packet `seq` (for `speech` when
    /// reported; `None` keeps the legacy cursor meaning). Returns the texts of
    /// sentences newly confirmed as played, in order.
    fn played_seq(&mut self, seq: u32, speech: Option<SpeechId>, now: Instant) -> Vec<String> {
        let mut finished = Vec::new();
        if let Some(id) = speech {
            let Some(idx) = self.index_of(id) else {
                return finished;
            };
            self.last_played_seq = Some(seq);
            // FIFO playback: reaching `idx` means every earlier finished
            // sentence has already finished playing on the client.
            for s in &mut self.sentences[..idx] {
                if s.status == Status::Played && !s.remote_played {
                    s.remote_played = true;
                    finished.push(s.text.clone());
                }
            }
            let s = &mut self.sentences[idx];
            s.remote_played_seq = Some(s.remote_played_seq.map_or(seq, |prev| prev.max(seq)));
            if s.status == Status::Played
                && !s.remote_played
                && s.last_seq.is_some_and(|last| seq >= last)
            {
                s.remote_played = true;
                self.last_completed_seq = Some(seq);
                finished.push(s.text.clone());
            } else if !s.remote_played {
                self.last_completed_seq = None;
            }
            return finished;
        }

        let prev = self.last_played_seq;
        let moved_on = self.last_completed_seq.is_none() && prev.is_some_and(|p| seq < p);
        let next_unplayed = |sentences: &[Sentence]| {
            sentences
                .iter()
                .position(|s| s.status != Status::Dropped && !s.remote_played)
        };
        // An ambiguous repeated `speech: None` report matching the seq that just
        // completed the previous sentence must not credit the next sentence unless
        // enough time has elapsed since its playback start for `seq + 1` packets.
        if self.last_completed_seq == Some(seq) && !moved_on {
            let could_have_played = next_unplayed(&self.sentences)
                .and_then(|i| self.playback_start(i))
                .is_some_and(|start| {
                    let elapsed_ms = now.saturating_duration_since(start).as_millis() as u64;
                    elapsed_ms / CLIENT_PACKET_MS > u64::from(seq)
                });
            if !could_have_played {
                return finished;
            }
        }
        self.last_played_seq = Some(seq);
        if moved_on
            && let Some(i) = next_unplayed(&self.sentences)
            && self.sentences[i].status == Status::Played
        {
            self.sentences[i].remote_played = true;
            finished.push(self.sentences[i].text.clone());
        }
        if let Some(i) = next_unplayed(&self.sentences) {
            let start = self.playback_start(i);
            let s = &mut self.sentences[i];
            let can_finish = s.last_seq.is_some_and(|last| {
                seq >= last
                    && start.is_none_or(|st| {
                        let elapsed_ms = now.saturating_duration_since(st).as_millis() as u64;
                        elapsed_ms / CLIENT_PACKET_MS > u64::from(last)
                    })
            });
            if s.status == Status::Played && can_finish {
                s.remote_played = true;
                self.last_completed_seq = Some(seq);
                finished.push(s.text.clone());
            } else {
                self.last_completed_seq = None;
            }
        }
        finished
    }

    /// The last ~2 s of the agent's speech on the device sink: the sentence
    /// playing and the one before it (76 §4.4 step 3).
    fn recent(&self) -> String {
        let end = self
            .sentences
            .iter()
            .rposition(|s| matches!(s.status, Status::Playing | Status::Played))
            .map_or(0, |i| i + 1);
        self.sentences[end.saturating_sub(2)..end]
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Client sink fallback timeout for one sentence: published audio duration +
/// [`PLAYBACK_TIMEOUT_GRACE`].
fn playback_timeout(s: &Sentence) -> Duration {
    let packets = s.last_seq.map_or(0, |last| u64::from(last) + 1);
    let samples = packets.saturating_mul(CLIENT_PACKET_SAMPLES);
    let audio_ms = samples.saturating_mul(1000) / u64::from(voice::out::RATE);
    Duration::from_millis(audio_ms) + PLAYBACK_TIMEOUT_GRACE
}

/// Map `heard_packets` out of `total_packets` to a word-boundary prefix of
/// `text`, never slicing inside a word or UTF-8 code point.
fn heard_prefix(text: &str, heard_packets: u64, total_packets: u64) -> &str {
    let trimmed = text.trim();
    if heard_packets == 0 || total_packets == 0 || trimmed.is_empty() {
        return "";
    }
    if heard_packets >= total_packets {
        return trimmed;
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.is_empty() {
        return "";
    }
    let keep_words = ((words.len() as u64)
        .saturating_mul(heard_packets)
        .saturating_add(total_packets / 2)
        / total_packets)
        .clamp(1, words.len() as u64) as usize;
    if keep_words >= words.len() {
        return trimmed;
    }
    let last = words[keep_words - 1];
    let end = (last.as_ptr() as usize - trimmed.as_ptr() as usize) + last.len();
    &trimmed[..end]
}

/// The candidate utterance while the agent speaks (76 §0.6).
#[derive(Debug)]
struct Candidate {
    /// Gate opened.
    onset: Instant,
    /// Utterance index once text named it.
    utterance: Option<u32>,
    /// First partial (or final) text.
    text: Option<String>,
    /// Whether `text` came from a final transcript (no later final will arrive).
    is_final: bool,
    /// Stage 1 reached: the player is paused (or `hold: none` let it run).
    holding: bool,
    /// The gate closed already.
    closed: bool,
    /// `true` when `text` is the already-validated unsent tail of a
    /// cap-submitted partial (`PostCapOpen::sent_fallback`), so `decide()` /
    /// `late_addition()` must not re-reject it as Noise, Backchannel, or Echo.
    post_cap_tail: bool,
}

/// Partial fallback pushed into `pending` awaiting its STT final.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingFallback {
    utterance: u32,
    index: usize,
    /// `true` while this utterance has not yet seen `Close`.
    open: bool,
}

/// State of the post-EOT grace window for `pending_fallback`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FallbackGrace {
    /// Not yet waited a grace for the current `pending_fallback`.
    Pending,
    /// EOT fired while holding only a partial; waiting [`LATE_FINAL_GRACE`] for its final.
    Waiting,
    /// Grace was superseded by further user speech before it expired.
    Done,
}

/// State for an open-gate utterance still open after a cap-forced [`Policy::submit`].
#[derive(Clone, Debug, PartialEq, Eq)]
struct PostCapOpen {
    /// Instant the cap-forced submit fired.
    onset: Instant,
    /// When the cap-forced submit sent a partial fallback for an utterance,
    /// `(utterance, sent_text)` so that utterance's late final delivers only
    /// the words not already sent.
    sent_fallback: Option<(u32, String)>,
}

impl PostCapOpen {
    fn remaining(&self, utterance: u32, text: String) -> String {
        match &self.sent_fallback {
            Some((u, sent)) if *u == utterance => unsent_tail(sent, &text),
            _ => text,
        }
    }
}

/// The state machine and everything it decides on. One per talk.
pub struct Policy {
    cfg: TalkConfig,
    sink: Sink,
    /// Where we are (76 §4.2).
    pub state: State,
    /// The agent's turn being spoken.
    pub ledger: Ledger,
    /// Streamed markdown of the current block run; `None` between blocks.
    md: Option<markdown::Text>,
    /// Bytes of `md` already spoken as committed blocks.
    spoken_to: usize,
    /// Sentences of the open prose block already spoken (76 §4.8).
    streamed: usize,
    /// Utterances of the turn being built, space-joined at submit.
    pending: Vec<String>,
    /// First onset of the turn being built.
    turn_start: Option<Instant>,
    /// Last close of the turn being built.
    turn_end: Option<Instant>,
    /// The next marker says `interrupted`.
    interrupted: bool,
    /// The barge-in candidate, while `Speaking`/`Holding`/`Thinking`.
    candidate: Option<Candidate>,
    /// An utterance stage 2 dismissed (backchannel/echo): its final is not text.
    discard: Option<u32>,
    /// The `Pause` reply, for the heard prefix at commit.
    played: Option<Played>,
    /// First `SpeechStarted` of the turn, for `Holding.since_speech_ms`.
    speech_start: Option<Instant>,
    /// We cancelled the turn ourselves; its `TurnFinished` is not news.
    cancelled: bool,
    /// The committed candidate's first words, for `Interrupted.text`.
    cut_text: Option<String>,
    /// Tool calls of the turn still running (145 §0.2), from `Input::Tools`.
    tools: u32,
    /// The spoken window as last told to the agent (145 §0.3); `true` is the
    /// predicate's value for a fresh `Listening` policy, `start` tells the agent.
    window: bool,
    /// Client sink: sentences recently confirmed played (or timed out), paired
    /// with the instant playback ended, for the post-playback echo tail.
    echo_tail: Vec<(String, Instant)>,
    /// Client sink: ledger index of the sentence `Timer::PlaybackTimeout` is
    /// currently armed for.
    playback_timeout_for: Option<usize>,
    /// Last `now` passed to [`Policy::step`] (used by [`Policy::commit`] for
    /// client-sink elapsed playback estimation without wall clock).
    last_now: Option<Instant>,
    /// Whether the VAD gate is currently open (`true` at `Onset`, `false` at `Close`).
    gate_open: bool,
    /// A committed cut-in (or late addition) entered `Listening` while the VAD
    /// gate was still open; `EndOfTurn` holds until `Close` arrives or this cap
    /// (`candidate.onset + OPEN_GATE_CAP`) is reached.
    gate_open_until: Option<Instant>,
    /// Partial fallback (closed or open-gate) pushed into `pending`.
    /// Later partials or a non-empty final for the same utterance replace that slot in place.
    pending_fallback: Option<PendingFallback>,
    /// Whether `EndOfTurn` has already granted [`LATE_FINAL_GRACE`] for `pending_fallback`.
    fallback_grace: FallbackGrace,
    /// A cap-forced [`Self::submit`] fired while the VAD gate was still open
    /// (no `Close` arrived before `gate_open_until`), recording the cap instant
    /// and any cap-submitted partial fallback. If that still-open utterance
    /// later produces a non-discarded final, route only its unsent words so
    /// none are lost or duplicated.
    post_cap_open: Option<PostCapOpen>,
    /// `TurnStarted.turn_seq` of a wake/external turn that arrived while
    /// `State::Listening` held an open gate, so its `TurnFinished` does not
    /// tear down the live utterance and an empty-gate cap expiry releases into it.
    deferred_turn: Option<i64>,
    /// The newest `set_status` line waiting for its turn to be spoken (newest wins).
    status_pending: Option<String>,
    /// The last status line handed to the speaker; an identical one is skipped.
    status_said: Option<String>,
}

impl Policy {
    /// A talk that just started, `Listening`.
    pub fn new(cfg: TalkConfig, sink: Sink) -> Self {
        Self {
            cfg,
            sink,
            state: State::Listening,
            ledger: Ledger::default(),
            md: None,
            spoken_to: 0,
            streamed: 0,
            pending: Vec::new(),
            turn_start: None,
            turn_end: None,
            interrupted: false,
            candidate: None,
            discard: None,
            played: None,
            speech_start: None,
            cancelled: false,
            cut_text: None,
            tools: 0,
            window: true,
            echo_tail: Vec::new(),
            playback_timeout_for: None,
            last_now: None,
            gate_open: false,
            gate_open_until: None,
            pending_fallback: None,
            fallback_grace: FallbackGrace::Pending,
            post_cap_open: None,
            deferred_turn: None,
            status_pending: None,
            status_said: None,
        }
    }

    /// The talk just started: the agent learns the talk is live with the window
    /// closed, then the predicate's own value (145 §0.3).
    pub fn start(&mut self) -> Vec<Action> {
        let mut out = vec![Action::Window(false)];
        self.window = false;
        self.sync_window(&mut out);
        out
    }

    /// 145 §0.3: harness inputs may start a turn only while nothing is being
    /// heard or said and no turn is being built — `turn_start` is set from the
    /// gate's first onset until the submit, so it covers both "the user is
    /// speaking" and "a turn is pending". Emitted on change only.
    fn sync_window(&mut self, out: &mut Vec<Action>) {
        let open = self.state == State::Listening
            && self.candidate.is_none()
            && self.turn_start.is_none()
            && !self.ledger.busy(self.sink);
        if open != self.window {
            self.window = open;
            out.push(Action::Window(open));
        }
    }

    /// Client sink: keep `Timer::PlaybackTimeout` armed for the head unplayed
    /// finished sentence, or cancel it when none is waiting for a `played_seq`.
    fn sync_playback_timeout(&mut self, out: &mut Vec<Action>) {
        if self.sink != Sink::Client {
            return;
        }
        let head = self.ledger.sentences.iter().position(|s| match s.status {
            Status::Queued | Status::Playing => true,
            Status::Played => !s.remote_played,
            Status::Dropped => false,
        });
        let target = head.filter(|&i| {
            let s = &self.ledger.sentences[i];
            s.status == Status::Played && !s.remote_played
        });
        match target {
            Some(i) if self.playback_timeout_for != Some(i) => {
                self.playback_timeout_for = Some(i);
                let after = playback_timeout(&self.ledger.sentences[i]);
                out.push(Action::Timer(Timer::PlaybackTimeout, Some(after)));
            }
            Some(_) => {}
            None => self.cancel_playback_timeout(out),
        }
    }

    fn cancel_playback_timeout(&mut self, out: &mut Vec<Action>) {
        if self.playback_timeout_for.take().is_some() {
            out.push(Action::Timer(Timer::PlaybackTimeout, None));
        }
    }

    fn record_echo_tail(&mut self, text: String, now: Instant) {
        self.echo_tail
            .retain(|(_, at)| now.saturating_duration_since(*at) <= ECHO_TAIL);
        self.echo_tail.push((text, now));
    }

    fn playback_timeout(&mut self, now: Instant, out: &mut Vec<Action>) {
        if self.sink != Sink::Client {
            return;
        }
        let Some(i) = self.playback_timeout_for.take() else {
            return;
        };
        if let Some(s) = self.ledger.sentences.get_mut(i)
            && s.status == Status::Played
            && !s.remote_played
        {
            tracing::debug!(
                index = i,
                speech = ?s.speech,
                last_seq = ?s.last_seq,
                "talk: client playback timeout expired; treating sentence as played"
            );
            s.remote_played = true;
            let text = s.text.clone();
            self.record_echo_tail(text, now);
        }
        self.sync_playback_timeout(out);
        self.release_status(out);
        self.maybe_listen(out);
        self.maybe_work(out);
    }

    /// `Speak` replied for ledger sentence `index`.
    pub fn spoken(&mut self, index: usize, speech: SpeechId) {
        if let Some(s) = self.ledger.sentences.get_mut(index) {
            s.speech = Some(speech);
        }
    }

    /// Ledger sentences `range` (responder mode, one briefing utterance): `None` while any is
    /// still to be heard; `Some(true)` when all played in full; `Some(false)` when one was
    /// dropped (cut, failed). A range past a reset ledger counts as dropped.
    pub fn settled(&self, range: std::ops::Range<usize>) -> Option<bool> {
        let Some(sentences) = self.ledger.sentences.get(range) else {
            return Some(false);
        };
        if sentences.iter().any(|s| s.unheard(self.sink)) {
            return None;
        }
        Some(sentences.iter().all(|s| s.status == Status::Played))
    }

    /// `Pause` replied: where the player stopped.
    pub fn paused(&mut self, played: Played) {
        self.played = Some(played);
    }

    /// `Speak` for ledger sentence `index` failed: it will never be heard.
    pub fn failed(&mut self, index: usize) -> Vec<Action> {
        let mut out = Vec::new();
        if let Some(s) = self.ledger.sentences.get_mut(index) {
            s.status = Status::Dropped;
            self.sync_playback_timeout(&mut out);
            self.release_status(&mut out);
            self.maybe_listen(&mut out);
            self.maybe_work(&mut out);
            self.sync_window(&mut out);
        }
        out
    }

    /// One input in; the actions out, in order.
    pub fn step(&mut self, input: Input, now: Instant) -> Vec<Action> {
        self.last_now = Some(now);
        let mut out = Vec::new();
        match input {
            Input::Onset => self.onset(now, &mut out),
            Input::Close => self.close(now, &mut out),
            Input::Text {
                utterance,
                text,
                is_final,
            } => self.text(utterance, text, is_final, now, &mut out),
            Input::Timer(Timer::EndOfTurn) => self.submit(now, &mut out),
            Input::Timer(Timer::Hold) => self.hold(now, &mut out),
            Input::Timer(Timer::Decide) => self.decide(now, &mut out),
            Input::Timer(Timer::PlaybackTimeout) => self.playback_timeout(now, &mut out),
            // A turn we cancelled may still stream a few deltas: not ours to speak.
            Input::Delta(text) if !self.cancelled => {
                self.md.get_or_insert_with(markdown::Text::new).push(&text);
                self.speak_committed(&mut out);
                self.speak_open(&mut out);
            }
            Input::Delta(_) => {}
            Input::BlockEnd => self.block_end(&mut out),
            // A turn typed elsewhere during the talk is spoken like ours.
            Input::TurnStarted(turn) => {
                if self.state == State::Listening {
                    let open_hold = self.gate_open_until.is_some()
                        || (self.gate_open
                            && self
                                .turn_start
                                .is_some_and(|onset| now < onset + OPEN_GATE_CAP));
                    if open_hold {
                        // The VAD gate is still open on an utterance in progress:
                        // do not submit early or drop the rest of the utterance.
                        // Bound an empty-pending hold with OPEN_GATE_CAP from
                        // onset so stopped frames cannot wedge Listening forever.
                        self.deferred_turn = Some(turn);
                        self.ledger.turn_done = false;
                        if self.gate_open_until.is_none() {
                            let cap = self.turn_start.unwrap_or(now) + OPEN_GATE_CAP;
                            self.gate_open_until = Some(cap);
                            out.push(Action::Timer(
                                Timer::EndOfTurn,
                                Some(cap.saturating_duration_since(now)),
                            ));
                        }
                    } else if !self.pending.is_empty() {
                        // Gate is closed and an EOT (or closed-partial grace) is
                        // pending: submit now so the incoming turn does not strand it.
                        if self.fallback_grace == FallbackGrace::Pending {
                            self.fallback_grace = FallbackGrace::Done;
                        }
                        out.push(Action::Timer(Timer::EndOfTurn, None));
                        self.submit(now, &mut out);
                    } else {
                        self.ledger = Ledger::default();
                        self.cancel_playback_timeout(&mut out);
                        self.reset_md();
                        self.speech_start = None;
                        self.tools = 0;
                        self.deferred_turn = None;
                        self.gate_open = false;
                        self.turn_start = None;
                        self.turn_end = None;
                        self.gate_open_until = None;
                        self.pending_fallback = None;
                        self.fallback_grace = FallbackGrace::Pending;
                        // Keep `post_cap_open`: the open utterance from a prior
                        // cap-forced submit may still finalize into this new turn.
                        self.set(State::Thinking, &mut out);
                    }
                }
                self.ledger.turn = Some(turn);
            }
            Input::TurnFinished(reason) => self.turn_finished(&reason, &mut out),
            Input::SpeechStarted(speech) => {
                if let Some(i) = self.ledger.index_of(speech) {
                    let s = &mut self.ledger.sentences[i];
                    s.status = Status::Playing;
                    s.started_at.get_or_insert(now);
                    out.push(Action::Saying {
                        speech,
                        text: s.text.clone(),
                    });
                    self.speech_start.get_or_insert(now);
                    if matches!(self.state, State::Thinking | State::Working) {
                        self.set(State::Speaking, &mut out);
                    }
                }
            }
            Input::SpeechFinished { speech, done } => {
                if let Some(i) = self.ledger.index_of(speech) {
                    let mut newly_played = None;
                    {
                        let s = &mut self.ledger.sentences[i];
                        if s.status != Status::Dropped {
                            s.status = if done {
                                Status::Played
                            } else {
                                Status::Dropped
                            };
                            if done && self.sink == Sink::Client && !s.remote_played {
                                let already_played = match (s.last_seq, s.remote_played_seq) {
                                    // Nothing was published to the client to play.
                                    (None, _) => true,
                                    (Some(last), Some(played)) => played >= last,
                                    (Some(_), None) => false,
                                };
                                if already_played {
                                    s.remote_played = true;
                                    newly_played = Some(s.text.clone());
                                }
                            }
                        }
                    }
                    if let Some(text) = newly_played {
                        self.record_echo_tail(text, now);
                    }
                    self.sync_playback_timeout(&mut out);
                    self.release_status(&mut out);
                    self.maybe_listen(&mut out);
                    self.maybe_work(&mut out);
                }
            }
            Input::Packet { speech, seq } => {
                if let Some(i) = self.ledger.index_of(speech) {
                    let s = &mut self.ledger.sentences[i];
                    s.first_packet_at.get_or_insert(now);
                    s.last_seq = Some(s.last_seq.map_or(seq, |prev| prev.max(seq)));
                }
            }
            Input::PlayedSeq { seq, speech } => {
                let finished = self.ledger.played_seq(seq, speech, now);
                for text in finished {
                    self.record_echo_tail(text, now);
                }
                self.sync_playback_timeout(&mut out);
                self.release_status(&mut out);
                self.maybe_listen(&mut out);
                self.maybe_work(&mut out);
            }
            // 145 §0.2: a tool batch runs with nothing to hear → `Working`;
            // the batch returned → `Thinking` until the next block.
            Input::Tools(n) => {
                self.tools = n;
                if n == 0 && self.state == State::Working {
                    self.set(State::Thinking, &mut out);
                }
                self.maybe_work(&mut out);
            }
            Input::Approval(summary) => {
                let text = format!("Waiting for your approval to run {summary}.");
                if let Some(text) = self.say(text, true, &mut out) {
                    out.push(Action::Announced(text));
                }
            }
            Input::Announce(text) => {
                if let Some(text) = self.say(text, true, &mut out) {
                    out.push(Action::Announced(text));
                    if self.state == State::Listening {
                        self.ledger.turn_done = true;
                        self.set(State::Thinking, &mut out);
                    }
                }
            }
            Input::Status(text) => self.status(&text, &mut out),
        }
        self.sync_window(&mut out);
        out
    }

    fn set(&mut self, state: State, out: &mut Vec<Action>) {
        if self.state != state {
            let before = self.threshold();
            self.state = state;
            out.push(Action::State(state));
            let after = self.threshold();
            if before != after {
                out.push(Action::VadThreshold(after));
            }
            // The user's floor: a status still waiting is stale.
            if state == State::Listening {
                self.status_pending = None;
            }
        }
    }

    /// The agent's `set_status` line, spoken as harness speech while a turn of
    /// the talk runs. A line equal to the last one spoken is skipped (and drops a
    /// pending one: the newest is what is already said); otherwise it becomes the
    /// pending status, replacing an older one, and is spoken once it is next.
    fn status(&mut self, text: &str, out: &mut Vec<Action>) {
        if self.state == State::Listening {
            return;
        }
        let mut line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            return;
        }
        if !line.ends_with(['.', '?', '!', '…']) {
            line.push('.');
        }
        if self.status_said.as_deref() == Some(line.as_str()) {
            self.status_pending = None;
            return;
        }
        self.status_pending = Some(line);
        self.release_status(out);
    }

    /// Speak the pending status once at most the sentence being heard is ahead
    /// of it: it queues behind that one and never cuts it off.
    fn release_status(&mut self, out: &mut Vec<Action>) {
        if self.status_pending.is_some()
            && matches!(
                self.state,
                State::Thinking | State::Working | State::Speaking
            )
            && self.ledger.waiting(self.sink) <= 1
        {
            self.say_status(out);
        }
    }

    /// Hand the pending status to the speaker and announce it.
    fn say_status(&mut self, out: &mut Vec<Action>) {
        let Some(line) = self.status_pending.take() else {
            return;
        };
        if let Some(text) = self.say(line.clone(), true, out) {
            out.push(Action::Announced(text));
        }
        self.status_said = Some(line);
    }

    /// The gate's speech threshold in the current state (76 §4.4 hysteresis).
    fn threshold(&self) -> f32 {
        match self.state {
            State::Speaking | State::Holding => self.cfg.barge_in_vad,
            _ => voice::vad::Gate::THRESHOLD,
        }
    }

    // ---- the user's side -------------------------------------------------

    fn onset(&mut self, now: Instant, out: &mut Vec<Action>) {
        self.gate_open = true;
        match self.state {
            State::Listening => {
                self.post_cap_open = None;
                self.turn_start.get_or_insert(now);
                if !self.pending.is_empty() {
                    let cap = *self.gate_open_until.get_or_insert(now + OPEN_GATE_CAP);
                    out.push(Action::Timer(
                        Timer::EndOfTurn,
                        Some(cap.saturating_duration_since(now)),
                    ));
                } else if let Some(cap) = self.gate_open_until {
                    out.push(Action::Timer(
                        Timer::EndOfTurn,
                        Some(cap.saturating_duration_since(now)),
                    ));
                } else {
                    out.push(Action::Timer(Timer::EndOfTurn, None));
                }
                if self.fallback_grace == FallbackGrace::Waiting {
                    self.fallback_grace = FallbackGrace::Done;
                }
            }
            State::Thinking | State::Speaking | State::Working => {
                self.post_cap_open = None;
                self.candidate = Some(Candidate {
                    onset: now,
                    utterance: None,
                    text: None,
                    is_final: false,
                    holding: false,
                    closed: false,
                    post_cap_tail: false,
                });
                out.push(Action::Timer(
                    Timer::Hold,
                    Some(Duration::from_millis(self.cfg.barge_in_min_ms)),
                ));
            }
            // A second onset while already deciding: the candidate stands.
            State::Holding | State::Idle | State::Interrupted => {}
        }
    }

    fn close(&mut self, now: Instant, out: &mut Vec<Action>) {
        self.gate_open = false;
        match self.state {
            State::Listening => {
                self.turn_end = Some(now);
                if let Some(fb) = self.pending_fallback.as_mut() {
                    fb.open = false;
                }
                if self.gate_open_until.take().is_some() {
                    if !self.pending.is_empty() {
                        // Use the full end-of-turn window rather than `end_of_turn_punct_ms`:
                        // `pending.last()` may be an earlier punctuated final while the
                        // utterance that just closed is still being finalized by STT.
                        out.push(Action::Timer(
                            Timer::EndOfTurn,
                            Some(Duration::from_millis(self.cfg.end_of_turn_ms)),
                        ));
                    } else {
                        out.push(Action::Timer(Timer::EndOfTurn, None));
                    }
                }
            }
            _ => {
                if let Some(c) = self.candidate.as_mut() {
                    c.closed = true;
                    if !c.holding {
                        // Shorter than `barge_in_min_ms`: a cough, a swallowed word.
                        self.candidate = None;
                        out.push(Action::Timer(Timer::Hold, None));
                    }
                }
            }
        }
    }

    fn text(
        &mut self,
        utterance: u32,
        text: String,
        is_final: bool,
        now: Instant,
        out: &mut Vec<Action>,
    ) {
        let discarded = self.discard == Some(utterance);
        if discarded && is_final {
            self.discard = None;
        }
        // An empty final (a cough the VAD opened on) is nothing for the frontend to show.
        if !text.is_empty() {
            out.push(Action::Heard {
                utterance,
                text: text.clone(),
                is_final,
            });
        }
        // 145 §0.2: speech while `Working` joins the running turn once the
        // utterance closes — no cancel, no submit, the work goes on.
        if self.state == State::Working {
            if let Some(c) = self
                .candidate
                .as_mut()
                .filter(|c| !discarded && c.utterance.is_none_or(|u| u == utterance))
            {
                c.utterance = Some(utterance);
                if is_final {
                    let onset = c.onset;
                    self.candidate = None;
                    if !text.is_empty() && self.classify_at(&text, now).is_none() {
                        let secs = now.duration_since(onset).as_millis().div_ceil(1000).max(1);
                        out.push(Action::Steer(format!("[spoken, {secs} s] {text}")));
                    }
                }
            } else if is_final
                && !discarded
                && self.candidate.is_none()
                && let Some(post_cap) = self.take_post_cap_open(utterance)
            {
                let matched_fallback = post_cap.sent_fallback.is_some();
                let full_text = text.clone();
                let rest = post_cap.remaining(utterance, text);
                let accept = if matched_fallback {
                    rest.chars().any(char::is_alphanumeric) && !self.is_echo_at(&full_text, now)
                } else {
                    !rest.is_empty() && self.classify_at(&rest, now).is_none()
                };
                if accept {
                    let secs = now
                        .duration_since(post_cap.onset)
                        .as_millis()
                        .div_ceil(1000)
                        .max(1);
                    out.push(Action::Steer(format!("[spoken, {secs} s] {rest}")));
                }
            }
            return;
        }
        // A partial without a word yet ("I", "a") is not text for the
        // candidate: wait for the next one or the deadline.
        let wordless = self.candidate.is_some()
            && !is_final
            && !text.is_empty()
            && self.classify_at(&text, now) == Some(ResumeReason::Noise);
        if let Some(c) = self.candidate.as_mut().filter(|_| !discarded) {
            c.utterance.get_or_insert(utterance);
            if c.utterance == Some(utterance) {
                if is_final {
                    c.is_final = true;
                    if !text.is_empty() {
                        c.text = Some(text.clone());
                    }
                    if c.holding {
                        self.settle(now, out);
                        return;
                    }
                } else if c.text.is_none() && !text.is_empty() && !wordless {
                    c.text = Some(text.clone());
                    if c.holding {
                        self.settle(now, out);
                        return;
                    }
                }
            }
        }
        // 76 §4.7: partials are for the frontend; while a turn is already
        // pending, non-empty partials push back the end-of-turn deadline so
        // speech in progress is not cut short. When the gate is open with only
        // a partial, keep it in `pending` as a bounded-cap fallback (just like
        // a closed partial) so frames stopping cannot lose it. Empty finals (a
        // cough the VAD opened on) do not start the timer.
        if !is_final {
            if self.state == State::Listening && !discarded && !text.is_empty() {
                if let Some(fb) = self.pending_fallback
                    && fb.utterance == utterance
                    && let Some(slot) = self.pending.get_mut(fb.index)
                {
                    *slot = text;
                    self.turn_end = Some(now);
                    if self.fallback_grace == FallbackGrace::Waiting {
                        self.fallback_grace = FallbackGrace::Done;
                    }
                    self.arm_end_of_turn(out);
                } else if !self.pending.is_empty() {
                    if self.fallback_grace == FallbackGrace::Waiting {
                        self.fallback_grace = FallbackGrace::Done;
                    }
                    self.arm_end_of_turn(out);
                } else if self.gate_open
                    && let Some(onset) = self.turn_start
                    && self.classify_at(&text, now) != Some(ResumeReason::Noise)
                    && !(self.sink == Sink::Client && self.is_echo_at(&text, now))
                {
                    self.pending.push(text);
                    self.pending_fallback = Some(PendingFallback {
                        utterance,
                        index: 0,
                        open: true,
                    });
                    self.fallback_grace = FallbackGrace::Pending;
                    self.turn_end = Some(now);
                    self.gate_open_until.get_or_insert(onset + OPEN_GATE_CAP);
                    self.arm_end_of_turn(out);
                }
            }
            return;
        }
        if discarded {
            return;
        }
        let post_cap = if self.candidate.is_none() {
            self.take_post_cap_open(utterance)
        } else {
            None
        };
        let matched_fallback = post_cap
            .as_ref()
            .is_some_and(|pc| pc.sent_fallback.is_some());
        let full_text = text.clone();
        let text = match post_cap.as_ref() {
            Some(pc) => pc.remaining(utterance, text),
            None => text,
        };
        if self.state != State::Listening {
            if let Some(post_cap) = post_cap
                && !text.is_empty()
            {
                let is_valid_tail =
                    text.chars().any(char::is_alphanumeric) && !self.is_echo_at(&full_text, now);
                match self.state {
                    State::Thinking
                        if if matched_fallback {
                            is_valid_tail
                        } else {
                            matches!(
                                self.classify_at(&text, now),
                                None | Some(ResumeReason::Backchannel)
                            )
                        } =>
                    {
                        self.candidate = Some(Candidate {
                            onset: post_cap.onset,
                            utterance: Some(utterance),
                            text: Some(text),
                            is_final: true,
                            holding: true,
                            closed: true,
                            post_cap_tail: matched_fallback,
                        });
                        self.late_addition(now, out);
                    }
                    State::Speaking
                        if if matched_fallback {
                            is_valid_tail
                        } else {
                            self.classify_at(&text, now).is_none()
                        } =>
                    {
                        self.candidate = Some(Candidate {
                            onset: post_cap.onset,
                            utterance: Some(utterance),
                            text: Some(text),
                            is_final: true,
                            holding: true,
                            closed: true,
                            post_cap_tail: matched_fallback,
                        });
                        self.pause(now, out);
                    }
                    _ => {}
                }
            }
            return;
        }
        if !text.is_empty()
            && let Some(pc) = post_cap
        {
            self.turn_start.get_or_insert(pc.onset);
        }
        if text.is_empty() {
            if self
                .pending_fallback
                .is_some_and(|fb| fb.utterance == utterance)
            {
                self.pending_fallback = None;
                if self.fallback_grace == FallbackGrace::Waiting {
                    self.fallback_grace = FallbackGrace::Pending;
                    out.push(Action::Timer(Timer::EndOfTurn, None));
                    self.submit(now, out);
                    return;
                }
            }
            // Nothing said yet: the turn's clock restarts at the next onset.
            if self.pending.is_empty() {
                self.turn_start = None;
                if let Some(turn) = self.deferred_turn.take() {
                    self.release_deferred_turn(turn, out);
                }
            }
            return;
        }
        if self.sink == Sink::Client && self.is_echo_at(&text, now) {
            tracing::debug!(candidate = text, "talk: dropped echo in listening");
            if let Some(fb) = self.pending_fallback
                && fb.utterance == utterance
                && fb.index + 1 == self.pending.len()
            {
                self.pending.pop();
                self.pending_fallback = None;
                self.fallback_grace = FallbackGrace::Pending;
                if self.pending.is_empty() {
                    self.gate_open_until = None;
                    out.push(Action::Timer(Timer::EndOfTurn, None));
                }
            }
            if self.pending.is_empty() {
                self.turn_start = None;
                self.turn_end = None;
            }
            return;
        }
        if let Some(fb) = self.pending_fallback
            && fb.utterance == utterance
            && let Some(slot) = self.pending.get_mut(fb.index)
        {
            *slot = text;
            self.pending_fallback = None;
            if self.fallback_grace == FallbackGrace::Waiting {
                self.fallback_grace = FallbackGrace::Pending;
                out.push(Action::Timer(Timer::EndOfTurn, None));
                self.submit(now, out);
                return;
            }
        } else {
            if self.fallback_grace == FallbackGrace::Waiting {
                self.fallback_grace = FallbackGrace::Done;
            }
            self.pending.push(text);
        }
        self.arm_end_of_turn(out);
    }

    /// Start the end-of-turn clock for the last pending utterance (76 §4.7).
    /// Open-gate holding is owned solely by [`Self::submit`].
    fn arm_end_of_turn(&self, out: &mut Vec<Action>) {
        let Some(last) = self.pending.last() else {
            return;
        };
        let wait = if last.ends_with(['.', '?', '!']) {
            Duration::from_millis(self.cfg.end_of_turn_punct_ms)
        } else {
            Duration::from_millis(self.cfg.end_of_turn_ms)
        };
        out.push(Action::Timer(Timer::EndOfTurn, Some(wait)));
    }

    /// Consume `post_cap_open` only if it has no `sent_fallback` or its
    /// `sent_fallback` matches `utterance`, so a synthetic final for another
    /// utterance without an intervening `Onset` cannot consume it.
    fn take_post_cap_open(&mut self, utterance: u32) -> Option<PostCapOpen> {
        let matches = self.post_cap_open.as_ref().is_some_and(|pc| {
            pc.sent_fallback
                .as_ref()
                .is_none_or(|(u, _)| *u == utterance)
        });
        if matches {
            self.post_cap_open.take()
        } else {
            None
        }
    }

    /// Hand control to a turn that arrived via `TurnStarted` while we held
    /// `Listening` for an open gate that ended without user speech.
    fn release_deferred_turn(&mut self, turn: i64, out: &mut Vec<Action>) {
        self.ledger.turn = Some(turn);
        let playing = self
            .ledger
            .sentences
            .iter()
            .any(|s| s.status == Status::Playing);
        if playing {
            self.set(State::Speaking, out);
        } else if self.tools > 0 && !self.ledger.busy(self.sink) {
            self.set(State::Working, out);
        } else {
            self.set(State::Thinking, out);
        }
    }

    /// The end-of-turn timer fired: `[spoken, N s] …` to the session.
    fn submit(&mut self, now: Instant, out: &mut Vec<Action>) {
        if self.state != State::Listening {
            return;
        }
        if self.pending.is_empty() {
            if let Some(cap) = self.gate_open_until {
                if now < cap {
                    out.push(Action::Timer(
                        Timer::EndOfTurn,
                        Some(cap.saturating_duration_since(now)),
                    ));
                    return;
                }
                self.gate_open_until = None;
                self.gate_open = false;
                self.turn_start = None;
                self.turn_end = None;
                if let Some(turn) = self.deferred_turn.take() {
                    self.release_deferred_turn(turn, out);
                }
            }
            return;
        }
        let cap_forced = if let Some(cap) = self.gate_open_until {
            if now < cap {
                out.push(Action::Timer(
                    Timer::EndOfTurn,
                    Some(cap.saturating_duration_since(now)),
                ));
                return;
            }
            self.gate_open_until = None;
            true
        } else {
            false
        };
        if !cap_forced
            && self.pending_fallback.is_some()
            && self.fallback_grace == FallbackGrace::Pending
        {
            self.fallback_grace = FallbackGrace::Waiting;
            out.push(Action::Timer(Timer::EndOfTurn, Some(LATE_FINAL_GRACE)));
            return;
        }
        let mut sent_fallback = None;
        if let Some(fb) = self.pending_fallback.take() {
            if cap_forced && fb.open {
                sent_fallback = self
                    .pending
                    .get(fb.index)
                    .cloned()
                    .map(|text| (fb.utterance, text));
                tracing::debug!(
                    utterance = fb.utterance,
                    "talk: submitted open-gate partial at cap; handing utterance to post_cap_open"
                );
            } else {
                self.discard = Some(fb.utterance);
                tracing::debug!(
                    utterance = fb.utterance,
                    "talk: submitted closed-partial fallback after grace; ignoring later final"
                );
            }
        }
        self.fallback_grace = FallbackGrace::Pending;
        self.deferred_turn = None;
        let start = self.turn_start.take().unwrap_or(now);
        let end = self.turn_end.take().unwrap_or(now);
        let secs = end.duration_since(start).as_millis().div_ceil(1000).max(1);
        let body = std::mem::take(&mut self.pending).join(" ");
        let interrupted = std::mem::take(&mut self.interrupted);
        let marker = if interrupted {
            format!("[spoken, {secs} s, interrupted] ")
        } else {
            format!("[spoken, {secs} s] ")
        };
        self.ledger = Ledger::default();
        self.cancel_playback_timeout(out);
        self.reset_md();
        self.speech_start = None;
        self.played = None;
        self.cancelled = false;
        self.tools = 0;
        self.post_cap_open = cap_forced.then_some(PostCapOpen {
            onset: now,
            sent_fallback,
        });
        out.push(Action::Submit {
            text: marker + &body,
            interrupted,
        });
        self.set(State::Thinking, out);
    }

    // ---- barge-in ----------------------------------------------------------

    /// Stage 1: the gate has been open `barge_in_min_ms`.
    fn hold(&mut self, now: Instant, out: &mut Vec<Action>) {
        let Some(c) = self.candidate.as_mut() else {
            return;
        };
        if c.closed {
            self.candidate = None;
            return;
        }
        c.holding = true;
        let (onset, has_text) = (c.onset, c.text.is_some());
        match self.state {
            // 76 §0.9, gated on a transcript: a noise the VAD opened on while
            // the model thinks must not throw the turn away (smoke, 2026-09-28).
            State::Thinking if has_text => self.late_addition(now, out),
            // `Working`: the utterance steers once it closes (`text`).
            State::Thinking | State::Working => {}
            State::Speaking => self.pause(now, out),
            _ => {
                // The turn ended under the candidate: it is ordinary speech now.
                self.turn_start.get_or_insert(onset);
                self.candidate = None;
            }
        }
    }

    /// Stage 1 in `Speaking`: pause the player, decide now or at the deadline.
    fn pause(&mut self, now: Instant, out: &mut Vec<Action>) {
        let Some(c) = self.candidate.as_ref() else {
            return;
        };
        let (onset, has_text) = (c.onset, c.text.is_some());
        if self.cfg.hold == crate::Hold::Pause && self.sink == Sink::Device {
            out.push(Action::Pause);
        }
        let since_speech_ms = self
            .speech_start
            .map_or(0, |t| now.duration_since(t).as_millis() as u64);
        out.push(Action::Holding { since_speech_ms });
        self.set(State::Holding, out);
        if has_text {
            self.decide(now, out);
        } else {
            let left =
                Duration::from_millis(self.cfg.decide_ms).saturating_sub(now.duration_since(onset));
            out.push(Action::Timer(Timer::Decide, Some(left)));
        }
    }

    /// A held candidate got its first text (or an empty final): resolve it.
    fn settle(&mut self, now: Instant, out: &mut Vec<Action>) {
        let has_text = self.candidate.as_ref().is_some_and(|c| c.text.is_some());
        match (self.state, has_text) {
            (State::Holding, _) => self.decide(now, out),
            (State::Thinking, true) => self.late_addition(now, out),
            (State::Speaking, true) => self.pause(now, out),
            (State::Working, _) => {}
            // Held for a noise that said nothing.
            _ => self.candidate = None,
        }
    }

    /// Stage 2: noise, backchannel, echo, or a real cut-in.
    fn decide(&mut self, now: Instant, out: &mut Vec<Action>) {
        if self.state != State::Holding {
            return;
        }
        let Some(c) = self.candidate.take() else {
            return;
        };
        out.push(Action::Timer(Timer::Decide, None));
        let resume = if c.post_cap_tail {
            None
        } else {
            match c.text.as_deref() {
                // Nothing said — closed, or still open at the deadline (steady
                // noise holds the gate and never yields a word): never a cut-in.
                None => Some(ResumeReason::Noise),
                Some(t) => self.classify_at(t, now),
            }
        };
        match resume {
            Some(reason) => {
                out.push(Action::Resume {
                    reason,
                    text: c.text,
                });
                self.played = None;
                // The dismissed utterance's later text is not a turn. The gate
                // must close and reopen before another candidate is held —
                // `onset` is the only place one is created.
                self.discard = c.utterance.filter(|_| !c.is_final);
                self.set(State::Speaking, out);
                self.maybe_listen(out);
                self.maybe_work(out);
            }
            None => {
                // The candidate is the first utterance of the next turn.
                self.turn_start = Some(c.onset);
                self.turn_end = Some(now);
                self.gate_open_until = (!c.closed).then_some(c.onset + OPEN_GATE_CAP);
                self.cut_text = c.text.clone();
                if let Some(t) = c.text.filter(|t| !t.is_empty()) {
                    let idx = self.pending.len();
                    self.pending.push(t);
                    if !c.is_final {
                        self.pending_fallback = c.utterance.map(|utterance| PendingFallback {
                            utterance,
                            index: idx,
                            open: !c.closed,
                        });
                        self.fallback_grace = FallbackGrace::Pending;
                    }
                }
                out.push(Action::Commit);
            }
        }
    }

    /// The five cuts (76 §4.5), given where the player was.
    pub fn commit(&mut self, played: Option<Played>) -> Vec<Action> {
        let mut out = Vec::new();
        let played = self.played.take().or(played);
        let full_heard = self.ledger.heard(self.sink, played);
        // 145 §0.6: harness speech was never the model's words.
        let mut kept_parts: Vec<&str> = self.ledger.sentences[..full_heard]
            .iter()
            .filter(|s| !s.harness)
            .map(|s| s.text.as_str())
            .collect();
        let mut heard = full_heard;
        if self.sink == Sink::Client {
            let mut idx = full_heard;
            while let Some(s) = self.ledger.sentences.get(idx) {
                let (heard_packets, total_packets) =
                    self.ledger.client_heard_packets(idx, self.last_now);
                if heard_packets == 0 {
                    break;
                }
                heard += 1;
                if !s.harness {
                    let prefix = heard_prefix(&s.text, heard_packets, total_packets);
                    if !prefix.is_empty() {
                        kept_parts.push(prefix);
                    }
                }
                if s.status == Status::Played && heard_packets >= total_packets {
                    idx += 1;
                } else {
                    break;
                }
            }
        }
        let kept = kept_parts.join(" ");
        let dropped = self.ledger.sentences.len() - heard;
        for s in &mut self.ledger.sentences[full_heard..] {
            s.status = Status::Dropped;
        }
        self.cancel_playback_timeout(&mut out);
        out.push(Action::StopSpeech);
        // 76 §7: a finished turn has its reply persisted in full — the heard
        // prefix is written over it; a running one is cut with `keep` and
        // answers with `TurnFinished { interrupted }`.
        match self.ledger.turn.filter(|_| self.ledger.turn_done) {
            Some(turn) => out.push(Action::Trim { turn, keep: kept }),
            None => {
                out.push(Action::Cancel(Some(kept)));
                self.cancelled = true;
            }
        }
        self.ledger.turn_done = true;
        self.reset_md();
        self.interrupted = true;
        out.push(Action::Interrupted {
            heard: heard as u32,
            dropped: dropped as u32,
            text: self.cut_text.take(),
        });
        self.set(State::Listening, &mut out);
        // A final that already arrived starts the end-of-turn clock now.
        self.arm_end_of_turn(&mut out);
        self.sync_window(&mut out);
        out
    }

    /// 76 §0.9: speech while `Thinking` — cancel the turn nothing was heard of;
    /// the new utterance is submitted on its own (the cancelled input's user
    /// row stays in history, so re-sending its text would duplicate it).
    fn late_addition(&mut self, now: Instant, out: &mut Vec<Action>) {
        let Some(c) = self.candidate.take() else {
            return;
        };
        if !c.post_cap_tail
            && self.sink == Sink::Client
            && c.text.as_deref().is_some_and(|t| self.is_echo_at(t, now))
        {
            tracing::debug!(
                candidate = c.text.as_deref().unwrap_or(""),
                "talk: dropped echo while thinking"
            );
            self.discard = c.utterance.filter(|_| !c.is_final);
            return;
        }
        out.push(Action::StopSpeech);
        out.push(Action::Cancel(None));
        self.cancelled = true;
        self.ledger = Ledger::default();
        self.cancel_playback_timeout(out);
        self.reset_md();
        self.turn_start = Some(c.onset);
        self.gate_open_until = (!c.closed).then_some(c.onset + OPEN_GATE_CAP);
        if let Some(t) = c.text.filter(|t| !t.is_empty()) {
            self.turn_end = Some(now);
            let idx = self.pending.len();
            self.pending.push(t);
            if !c.is_final {
                self.pending_fallback = c.utterance.map(|utterance| PendingFallback {
                    utterance,
                    index: idx,
                    open: !c.closed,
                });
                self.fallback_grace = FallbackGrace::Pending;
            }
        }
        self.set(State::Listening, out);
        self.arm_end_of_turn(out);
    }

    /// Why the candidate's text is not a cut-in; `None` = real (76 §4.4 steps 2–4).
    /// Real needs a word: a token outside `talk.backchannels` of two or more
    /// characters once punctuation is stripped — "I", "a" and a lone "." are noise.
    fn classify_at(&self, text: &str, now: Instant) -> Option<ResumeReason> {
        let words: Vec<String> = normalize(text);
        let list: Vec<Vec<String>> = self.cfg.backchannels.iter().map(|b| normalize(b)).collect();
        // Tokens outside the list (a listed multi-word phrase counts as one hit).
        let mut i = 0;
        let mut strangers: Vec<&str> = Vec::new();
        while i < words.len() {
            let hit = list
                .iter()
                .filter(|p| !p.is_empty() && words[i..].starts_with(p))
                .map(Vec::len)
                .max();
            match hit {
                Some(n) => i += n,
                None => {
                    strangers.push(&words[i]);
                    i += 1;
                }
            }
        }
        if !words.is_empty() && strangers.is_empty() {
            Some(ResumeReason::Backchannel)
        } else if self.is_echo_at(text, now) {
            Some(ResumeReason::Echo)
        } else if strangers.iter().any(|w| w.chars().count() >= 2) {
            None
        } else {
            Some(ResumeReason::Noise)
        }
    }

    /// Sentences currently being heard (or recently finished within [`ECHO_TAIL`]
    /// on the client sink).
    fn recent_at(&self, now: Instant) -> String {
        match self.sink {
            Sink::Device => self.ledger.recent(),
            Sink::Client => {
                let mut parts: Vec<&str> = self
                    .echo_tail
                    .iter()
                    .filter(|(_, at)| now.saturating_duration_since(*at) <= ECHO_TAIL)
                    .map(|(text, _)| text.as_str())
                    .collect();
                for s in &self.ledger.sentences {
                    if matches!(s.status, Status::Playing | Status::Played) && !s.remote_played {
                        parts.push(s.text.as_str());
                    }
                }
                parts.join(" ")
            }
        }
    }

    fn is_echo_at(&self, text: &str, now: Instant) -> bool {
        let recent = self.recent_at(now);
        let echo = is_echo(text, &recent, self.cfg.echo_ratio);
        if echo {
            tracing::debug!(candidate = text, recent, "talk: barge-in rejected as echo");
        }
        echo
    }

    #[cfg(test)]
    fn classify(&self, text: &str) -> Option<ResumeReason> {
        self.classify_at(text, Instant::now())
    }

    #[cfg(test)]
    fn is_echo(&self, text: &str) -> bool {
        self.is_echo_at(text, Instant::now())
    }

    // ---- the agent's side --------------------------------------------------

    /// Speak the blocks `md` committed since the last call (76 §4.8), minus
    /// the sentences [`Self::speak_open`] already streamed from the first of them.
    fn speak_committed(&mut self, out: &mut Vec<Action>) {
        let Some(md) = self.md.as_ref() else { return };
        let end = md.committed();
        if end <= self.spoken_to {
            return;
        }
        let spoken = markdown::spoken(&md.raw()[self.spoken_to..end]);
        self.spoken_to = end;
        let streamed = std::mem::take(&mut self.streamed);
        for line in spoken.lines().flat_map(sentences).skip(streamed) {
            self.say(line, false, out);
        }
    }

    /// 76 §4.8: the open block, while it is plain prose, is spoken sentence by
    /// sentence as it streams; its last fragment waits for the close. Any other
    /// kind (list, heading, fence, quote, table) waits for the close whole.
    /// ponytail: re-splits the whole open block per delta — O(n²) in a
    /// paragraph's length, fine for spoken-sized paragraphs.
    fn speak_open(&mut self, out: &mut Vec<Action>) {
        let Some(md) = self.md.as_ref() else { return };
        let tail = &md.raw()[md.committed()..];
        if !is_prose(tail) {
            return;
        }
        let spoken = markdown::spoken(tail);
        // `spoken` trims the tail and ends it with punctuation: its last
        // sentence is complete only once the raw text has whitespace after
        // terminal punctuation — then the splitter sees that whitespace too.
        let ended =
            tail.ends_with(char::is_whitespace) && tail.trim_end().ends_with(['.', '?', '!']);
        let text = if ended { spoken + " " } else { spoken };
        let (done, _) = split(&text);
        for line in done.into_iter().skip(self.streamed) {
            // Unbalanced inline markup (`**Bold. text**` half-arrived) reads as
            // literal; the close renders it clean, so hold from here on. `|`:
            // a later line may still turn the paragraph into a table.
            if line.contains(['*', '_', '`', '[', '<', '~', '|']) {
                break;
            }
            self.streamed += 1;
            self.say(line, false, out);
        }
    }

    /// Hand one sentence to the speaker through the envelope guard (145 §0.7):
    /// ledger entry, then `Speak`. Returns the text as spoken, `None` if dropped.
    fn say(&mut self, text: String, harness: bool, out: &mut Vec<Action>) -> Option<String> {
        // The model's next sentence comes after the status it set before it.
        if !harness {
            self.say_status(out);
        }
        let text = guard(&text)?;
        self.ledger.sentences.push(Sentence {
            text: text.clone(),
            speech: None,
            status: Status::Queued,
            harness,
            last_seq: None,
            remote_played_seq: None,
            remote_played: false,
            started_at: None,
            first_packet_at: None,
        });
        out.push(Action::Speak {
            index: self.ledger.sentences.len() - 1,
            text: text.clone(),
        });
        Some(text)
    }

    /// Forget the block run.
    fn reset_md(&mut self) {
        self.md = None;
        self.spoken_to = 0;
        self.streamed = 0;
    }

    /// Close the block run: the tail is a block too.
    fn block_end(&mut self, out: &mut Vec<Action>) {
        if let Some(md) = self.md.as_mut() {
            md.finish();
        }
        self.speak_committed(out);
        self.reset_md();
    }

    fn turn_finished(&mut self, reason: &str, out: &mut Vec<Action>) {
        if std::mem::take(&mut self.cancelled) {
            return;
        }
        self.tools = 0;
        let deferred = self.deferred_turn.take();
        let wake_in_listening = self.state == State::Listening && deferred.is_some();
        match reason {
            // Someone else cut the turn (Esc in the TUI): nothing more to say.
            "cancelled" | "interrupted" | "error" => {
                self.reset_md();
                if self.ledger.busy(self.sink) {
                    out.push(Action::StopSpeech);
                }
                for s in &mut self.ledger.sentences {
                    if matches!(s.status, Status::Queued | Status::Playing)
                        || (self.sink == Sink::Client
                            && s.status == Status::Played
                            && !s.remote_played)
                    {
                        s.status = Status::Dropped;
                    }
                }
                self.cancel_playback_timeout(out);
                self.ledger.turn_done = true;
                if !wake_in_listening {
                    self.candidate = None;
                    self.gate_open = false;
                    self.gate_open_until = None;
                    self.pending_fallback = None;
                    self.fallback_grace = FallbackGrace::Pending;
                    self.post_cap_open = None;
                    out.push(Action::Timer(Timer::Hold, None));
                    out.push(Action::Timer(Timer::Decide, None));
                    if matches!(
                        self.state,
                        State::Thinking | State::Working | State::Speaking | State::Holding
                    ) {
                        self.set(State::Listening, out);
                    }
                }
            }
            _ => {
                self.block_end(out);
                self.ledger.turn_done = true;
                self.maybe_listen(out);
            }
        }
    }

    /// Turn finished and the queue drained → `Listening` (76 §4.8). A candidate
    /// still held under the finished turn is ordinary speech now.
    fn maybe_listen(&mut self, out: &mut Vec<Action>) {
        if self.ledger.turn_done
            && !self.ledger.busy(self.sink)
            && matches!(
                self.state,
                State::Thinking | State::Working | State::Speaking
            )
        {
            if let Some(c) = self.candidate.take() {
                self.turn_start.get_or_insert(c.onset);
            }
            self.set(State::Listening, out);
        }
    }

    /// 145 §0.2: calls of the turn are running and nothing is left to hear →
    /// `Working`. From `Thinking` on `Tools(n > 0)`; from `Speaking` when the
    /// queue drains under an outstanding call (the pre-tool narration ended),
    /// so a remark then steers instead of cutting the work.
    fn maybe_work(&mut self, out: &mut Vec<Action>) {
        if self.tools > 0
            && !self.ledger.busy(self.sink)
            && !self.ledger.turn_done
            && matches!(self.state, State::Thinking | State::Speaking)
        {
            self.set(State::Working, out);
        }
    }
}

/// Harness envelope tags that must never be heard (145 §0.7).
const ENVELOPES: &[&str] = &[
    "job_result",
    "job_idle",
    "reminder",
    "message",
    "until",
    "schedule",
    "knowledge",
    "surface_error",
    "nudge",
];

/// 145 §0.7, the envelope guard: `None` for a sentence carrying a harness
/// tag (`</?(job_result|…)\b`); otherwise the sentence with `_` inside a
/// snake_case identifier (`[a-z0-9]+(_[a-z0-9]+)+`) read as a space.
pub fn guard(text: &str) -> Option<String> {
    let word = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let tagged = text.match_indices('<').any(|(i, _)| {
        let rest = text[i + 1..].trim_start_matches('/');
        ENVELOPES.iter().any(|t| {
            rest.starts_with(t)
                && !rest[t.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
        })
    });
    if tagged {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let out = chars
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let snake = c == '_'
                && i > 0
                && word(chars[i - 1])
                && chars.get(i + 1).is_some_and(|&n| word(n));
            if snake { ' ' } else { c }
        })
        .collect();
    Some(out)
}

/// Abbreviations whose `.` does not end a sentence, lowercased.
const ABBREVIATIONS: &[&str] = &[
    "e.g.", "i.e.", "vs.", "cf.", "approx.", "dr.", "mr.", "mrs.", "ms.", "prof.", "st.",
];

/// One `spoken` line (a block) → its sentences: split after `.`, `?`, `!`
/// followed by whitespace, except after one of [`ABBREVIATIONS`]; a decimal
/// (`3.5 s`) has no whitespace after its dot and stays whole. Known misses:
/// an unlisted abbreviation or initial ("Jan. 5", "J. Smith", "etc. and")
/// splits; a listed one that really ends a sentence ("… Main St. Next")
/// joins it to the next. Both only move a sentence boundary, never a word.
pub fn sentences(line: &str) -> Vec<String> {
    let (mut out, rest) = split(line.trim());
    if !rest.is_empty() {
        out.push(rest.to_owned());
    }
    out
}

/// `text` → its complete sentences (terminal punctuation, then whitespace)
/// and the unfinished rest, each trimmed. The one splitter: [`sentences`]
/// and the open-block stream (76 §4.8) both cut here.
fn split(text: &str) -> (Vec<String>, &str) {
    let mut out = Vec::new();
    let mut from = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if matches!(c, '.' | '?' | '!') && chars.peek().is_some_and(|(_, n)| n.is_whitespace()) {
            let s = text[from..=i].trim();
            if c == '.' && is_abbreviation(s) {
                continue;
            }
            out.push(s.to_owned());
            from = i + 1;
        }
    }
    (out, text[from..].trim())
}

/// The sentence so far ends in a listed abbreviation ("(e.g.", "Dr.").
fn is_abbreviation(s: &str) -> bool {
    let word = s.rsplit(char::is_whitespace).next().unwrap_or_default();
    let word = word.trim_start_matches(|c: char| !c.is_alphanumeric());
    ABBREVIATIONS.iter().any(|a| word.eq_ignore_ascii_case(a))
}

/// The open block is one paragraph that can no longer become another kind
/// (76 §4.8). A list marker, heading, fence or quote already parses as such;
/// a table is a paragraph until its delimiter row arrives, so a first line
/// holding `|` waits; a second block in the tail means mdstream is about to
/// commit the first — wait for that.
fn is_prose(tail: &str) -> bool {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    if tail
        .trim_start()
        .lines()
        .next()
        .is_none_or(|l| l.contains('|'))
    {
        return false;
    }
    let opts = Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut ev = Parser::new_ext(tail, opts);
    matches!(ev.next(), Some(Event::Start(Tag::Paragraph)))
        && ev
            .skip_while(|e| *e != Event::End(TagEnd::Paragraph))
            .nth(1)
            .is_none()
}

/// Lowercase words without punctuation.
fn normalize(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric() || *c == '-')
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Return the suffix of `final_text` not already covered by `sent`, matching
/// word-by-word after [`normalize`] so punctuation/casing changes on the sent
/// prefix do not cause duplicates.
fn unsent_tail(sent: &str, final_text: &str) -> String {
    let sent_words = normalize(sent);
    let tokens: Vec<&str> = final_text.split_whitespace().collect();
    let mut si = 0;
    let mut fi = 0;
    while si < sent_words.len() && fi < tokens.len() {
        let norm: String = tokens[fi]
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-')
            .flat_map(char::to_lowercase)
            .collect();
        if norm.is_empty() {
            fi += 1;
            continue;
        }
        if norm == sent_words[si] {
            si += 1;
            fi += 1;
        } else {
            break;
        }
    }
    if si > 0 {
        while fi < tokens.len() && tokens[fi].chars().all(|c| !c.is_alphanumeric() && c != '-') {
            fi += 1;
        }
    }
    tokens[fi..].join(" ")
}

/// `1 − distance / longest`; 1.0 for two empty strings.
pub fn ratio(a: &str, b: &str) -> f32 {
    let longest = a.chars().count().max(b.chars().count());
    if longest == 0 {
        return 1.0;
    }
    1.0 - strsim::levenshtein(a, b) as f32 / longest as f32
}

/// The candidate is (fuzzily) a run of words the agent just said (76 §4.4 step 3).
pub fn is_echo(candidate: &str, recent: &str, min_ratio: f32) -> bool {
    let c = normalize(candidate);
    let r = normalize(recent);
    if c.is_empty() || r.is_empty() || c.len() > r.len() {
        return false;
    }
    let c = c.join(" ");
    r.windows(c.split(' ').count())
        .any(|w| ratio(&c, &w.join(" ")) >= min_ratio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Hold;

    fn ms(t: Instant, n: u64) -> Instant {
        t + Duration::from_millis(n)
    }

    fn policy(sink: Sink) -> (Policy, Instant) {
        let t0 = Instant::now();
        (Policy::new(TalkConfig::default(), sink), t0)
    }

    fn final_text(p: &mut Policy, u: u32, text: &str, at: Instant) -> Vec<Action> {
        p.step(
            Input::Text {
                utterance: u,
                text: text.into(),
                is_final: true,
            },
            at,
        )
    }

    fn timer(actions: &[Action], t: Timer) -> Option<Option<Duration>> {
        actions.iter().rev().find_map(|a| match a {
            Action::Timer(k, d) if *k == t => Some(*d),
            _ => None,
        })
    }

    /// Talk the agent into `Speaking` with `n` sentences: the first playing, the rest queued.
    fn speaking(p: &mut Policy, t0: Instant, sentences: &[&str]) -> Vec<SpeechId> {
        p.step(Input::Onset, t0);
        final_text(p, 0, "Hello.", ms(t0, 500));
        p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 750));
        assert_eq!(p.state, State::Thinking);
        p.step(Input::TurnStarted(7), ms(t0, 800));
        let md = sentences.join(" ");
        // Complete sentences stream at the delta (76 §4.8), the last one at the close.
        let mut acts = p.step(Input::Delta(md), ms(t0, 1000));
        acts.extend(p.step(Input::TurnFinished("end_turn".into()), ms(t0, 1100)));
        let ids: Vec<SpeechId> = acts
            .iter()
            .filter_map(|a| match a {
                Action::Speak { index, .. } => {
                    let id = SpeechId::new();
                    p.spoken(*index, id);
                    Some(id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), sentences.len());
        p.step(Input::SpeechStarted(ids[0]), ms(t0, 1300));
        assert_eq!(p.state, State::Speaking);
        ids
    }

    #[test]
    fn end_of_turn_timing_with_and_without_punctuation() {
        let (mut p, t0) = policy(Sink::Device);
        p.step(Input::Onset, t0);
        let a = final_text(&mut p, 0, "what time is it", ms(t0, 1200));
        assert_eq!(
            timer(&a, Timer::EndOfTurn),
            Some(Some(Duration::from_millis(700)))
        );
        // An onset inside the window holds the turn open up to `OPEN_GATE_CAP`
        // rather than cancelling end-of-turn outright.
        let a = p.step(Input::Onset, ms(t0, 1500));
        assert_eq!(timer(&a, Timer::EndOfTurn), Some(Some(OPEN_GATE_CAP)));
        p.step(Input::Close, ms(t0, 2300));
        let a = final_text(&mut p, 1, "in Lisbon?", ms(t0, 2400));
        assert_eq!(
            timer(&a, Timer::EndOfTurn),
            Some(Some(Duration::from_millis(250)))
        );
        // Empty finals are ignored: no timer, no text.
        let a = final_text(&mut p, 2, "", ms(t0, 2500));
        assert!(timer(&a, Timer::EndOfTurn).is_none());
        let a = p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 2650));
        assert_eq!(
            a,
            vec![
                Action::Submit {
                    text: "[spoken, 3 s] what time is it in Lisbon?".into(),
                    interrupted: false,
                },
                Action::State(State::Thinking),
            ]
        );
        // Partials are for the frontend only.
        let (mut p, t0) = policy(Sink::Device);
        let a = p.step(
            Input::Text {
                utterance: 0,
                text: "what".into(),
                is_final: false,
            },
            t0,
        );
        assert_eq!(
            a,
            vec![Action::Heard {
                utterance: 0,
                text: "what".into(),
                is_final: false
            }]
        );
    }

    #[test]
    fn classifier_backchannel_echo_real() {
        let (mut p, t0) = policy(Sink::Device);
        p.ledger.sentences.push(Sentence {
            text: "The build is green.".into(),
            speech: None,
            status: Status::Played,
            harness: false,
            last_seq: None,
            remote_played_seq: None,
            remote_played: false,
            started_at: None,
            first_packet_at: None,
        });
        p.ledger.sentences.push(Sentence {
            text: "Two tests were skipped on the way.".into(),
            speech: None,
            status: Status::Playing,
            harness: false,
            last_seq: None,
            remote_played_seq: None,
            remote_played: false,
            started_at: None,
            first_packet_at: None,
        });
        use ResumeReason::*;
        assert_eq!(p.classify("Yeah."), Some(Backchannel));
        assert_eq!(p.classify("mm-hmm, okay"), Some(Backchannel));
        assert_eq!(p.classify("I see"), Some(Backchannel));
        assert_eq!(p.classify("yeah but wait"), None);
        // No word: nothing, punctuation, single letters, a backchannel plus a letter.
        assert_eq!(p.classify(""), Some(Noise));
        assert_eq!(p.classify("."), Some(Noise));
        assert_eq!(p.classify("I"), Some(Noise));
        assert_eq!(p.classify("a"), Some(Noise));
        assert_eq!(p.classify("yeah a"), Some(Noise));
        assert_eq!(p.classify("no"), None);
        assert_eq!(p.classify("two tests were skipped"), Some(Echo));
        assert!(p.is_echo("two tests were skipped"));
        assert!(p.is_echo("the build is green"));
        assert!(p.is_echo("tests were skip"));
        assert!(!p.is_echo("stop, that is wrong"));
        assert!(!p.is_echo("the build is red and the tests were skipped on the way home"));
        assert!((ratio("kitten", "sitting") - (1.0 - 3.0 / 7.0)).abs() < 1e-6);
        assert_eq!(ratio("", ""), 1.0);
        let _ = t0;
    }

    #[test]
    fn heard_prefix_from_ledger_and_position() {
        let (mut p, _) = policy(Sink::Device);
        let ids: Vec<SpeechId> = (0..4).map(|_| SpeechId::new()).collect();
        for (i, id) in ids.iter().enumerate() {
            p.ledger.sentences.push(Sentence {
                text: format!("s{i}."),
                speech: Some(*id),
                status: match i {
                    0 | 1 => Status::Played,
                    2 => Status::Playing,
                    _ => Status::Queued,
                },
                harness: false,
                last_seq: None,
                remote_played_seq: None,
                remote_played: false,
                started_at: None,
                first_packet_at: None,
            });
        }
        let at = |id: Option<SpeechId>| {
            Some(Played {
                id,
                seq: 3,
                samples: 0,
            })
        };
        // The player is inside sentence 2: 0 and 1 were heard.
        assert_eq!(p.ledger.heard(Sink::Device, at(Some(ids[2]))), 2);
        // The player is still inside sentence 1 (all of it in the ring): only 0.
        assert_eq!(p.ledger.heard(Sink::Device, at(Some(ids[1]))), 1);
        // Between utterances: the leading `Played` run.
        assert_eq!(p.ledger.heard(Sink::Device, at(None)), 2);
        assert_eq!(p.ledger.heard(Sink::Device, None), 2);

        // Client sink: `played_seq` advances the cursor, one utterance at a time.
        let (mut p, _) = policy(Sink::Client);
        for (i, id) in ids.iter().enumerate() {
            p.ledger.sentences.push(Sentence {
                text: format!("s{i}."),
                speech: Some(*id),
                status: if i < 3 {
                    Status::Played
                } else {
                    Status::Playing
                },
                harness: false,
                last_seq: Some([4, 9, 2, 7][i]),
                remote_played_seq: None,
                remote_played: false,
                started_at: None,
                first_packet_at: None,
            });
        }
        p.step(
            Input::PlayedSeq {
                seq: 3,
                speech: None,
            },
            Instant::now(),
        );
        assert_eq!(p.ledger.heard(Sink::Client, None), 0);
        p.step(
            Input::PlayedSeq {
                seq: 4,
                speech: None,
            },
            Instant::now(),
        );
        assert_eq!(p.ledger.heard(Sink::Client, None), 1);
        p.step(
            Input::PlayedSeq {
                seq: 6,
                speech: None,
            },
            Instant::now(),
        );
        assert_eq!(p.ledger.heard(Sink::Client, None), 1);
        // The seq dropped: the client moved on past sentence 1 (its tail packet
        // ended between two reports); sentence 2's seq 2 ends it too.
        p.step(
            Input::PlayedSeq {
                seq: 2,
                speech: None,
            },
            Instant::now(),
        );
        assert_eq!(p.ledger.heard(Sink::Client, None), 3);
        // The one still playing never counts.
        p.step(
            Input::PlayedSeq {
                seq: 7,
                speech: None,
            },
            Instant::now(),
        );
        assert_eq!(p.ledger.heard(Sink::Client, None), 3);
    }

    #[test]
    fn barge_in_commits_the_five_cuts_and_marks_the_next_input() {
        let (mut p, t0) = policy(Sink::Device);
        let ids = speaking(&mut p, t0, &["One.", "Two.", "Three."]);
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 2000),
        );
        p.step(Input::SpeechStarted(ids[1]), ms(t0, 2001));
        // Stage 1.
        let a = p.step(Input::Onset, ms(t0, 3000));
        assert_eq!(
            timer(&a, Timer::Hold),
            Some(Some(Duration::from_millis(400)))
        );
        let a = p.step(Input::Timer(Timer::Hold), ms(t0, 3400));
        assert_eq!(
            a,
            vec![
                Action::Pause,
                Action::Holding {
                    since_speech_ms: 2100
                },
                Action::State(State::Holding),
                Action::Timer(Timer::Decide, Some(Duration::from_millis(500))),
            ]
        );
        p.paused(Played {
            id: Some(ids[1]),
            seq: 2,
            samples: 0,
        });
        // Stage 2: a real cut-in on the first partial.
        let a = p.step(
            Input::Text {
                utterance: 1,
                text: "no wait".into(),
                is_final: false,
            },
            ms(t0, 3500),
        );
        assert!(a.contains(&Action::Commit));
        let a = p.commit(None);
        assert_eq!(
            a,
            vec![
                Action::StopSpeech,
                Action::Trim {
                    turn: 7,
                    keep: "One.".into()
                },
                Action::Interrupted {
                    heard: 1,
                    dropped: 2,
                    text: Some("no wait".into()),
                },
                Action::State(State::Listening),
                Action::VadThreshold(voice::vad::Gate::THRESHOLD),
                Action::Timer(Timer::EndOfTurn, Some(Duration::from_millis(700))),
            ]
        );
        assert_eq!(p.ledger.sentences[1].status, Status::Dropped);
        // No `TurnFinished` follows a trim; the candidate finishes the turn and
        // its marker still says interrupted.
        p.step(Input::Close, ms(t0, 4000));
        final_text(&mut p, 1, "no wait, use the other one", ms(t0, 4100));
        let a = p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 4800));
        assert_eq!(
            a[0],
            Action::Submit {
                text: "[spoken, 1 s, interrupted] no wait, use the other one".into(),
                interrupted: true,
            }
        );
        assert_eq!(p.state, State::Thinking);
    }

    #[test]
    fn backchannel_resumes_and_its_final_is_not_text() {
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["One.", "Two."]);
        p.step(Input::Onset, ms(t0, 3000));
        p.step(Input::Timer(Timer::Hold), ms(t0, 3400));
        assert_eq!(p.state, State::Holding);
        let a = p.step(
            Input::Text {
                utterance: 1,
                text: "Mhm.".into(),
                is_final: false,
            },
            ms(t0, 3500),
        );
        assert!(a.contains(&Action::Resume {
            reason: ResumeReason::Backchannel,
            text: Some("Mhm.".into()),
        }));
        assert_eq!(p.state, State::Speaking);
        // Its final neither reaches the frontend as text nor the pending turn.
        p.step(Input::Close, ms(t0, 3600));
        let a = final_text(&mut p, 1, "Mhm.", ms(t0, 3700));
        assert_eq!(
            a,
            vec![Action::Heard {
                utterance: 1,
                text: "Mhm.".into(),
                is_final: true
            }]
        );
        assert!(p.pending.is_empty());
        // A cough shorter than the hold never holds.
        let a = p.step(Input::Onset, ms(t0, 4000));
        assert!(timer(&a, Timer::Hold).is_some());
        let a = p.step(Input::Close, ms(t0, 4200));
        assert_eq!(timer(&a, Timer::Hold), Some(None));
        assert_eq!(p.step(Input::Timer(Timer::Hold), ms(t0, 4400)), vec![]);
        assert_eq!(p.state, State::Speaking);
        // Held, then closed with an empty final: a noise, playback resumes.
        p.step(Input::Onset, ms(t0, 4500));
        p.step(Input::Timer(Timer::Hold), ms(t0, 4900));
        assert_eq!(p.state, State::Holding);
        p.step(Input::Close, ms(t0, 4950));
        let a = final_text(&mut p, 3, "", ms(t0, 4960));
        assert!(
            a.contains(&Action::Resume {
                reason: ResumeReason::Noise,
                text: None,
            }),
            "{a:?}"
        );
        assert_eq!(p.state, State::Speaking);
    }

    /// FIX-1: steady noise (an aquarium) holds the gate open past the hold and
    /// never yields a word. At the deadline it resumes as noise — no commit,
    /// no cancel, no trim — and cannot hold again until the gate closes and
    /// reopens.
    #[test]
    fn open_and_wordless_at_the_deadline_is_noise_and_needs_a_new_onset() {
        let (mut p, t0) = policy(Sink::Device);
        let ids = speaking(&mut p, t0, &["One.", "Two."]);
        p.step(Input::Onset, ms(t0, 3000));
        let a = p.step(Input::Timer(Timer::Hold), ms(t0, 3400));
        assert!(a.contains(&Action::Pause));
        assert_eq!(p.state, State::Holding);
        // A wordless partial does not settle the hold.
        let a = p.step(
            Input::Text {
                utterance: 1,
                text: "I".into(),
                is_final: false,
            },
            ms(t0, 3600),
        );
        assert_eq!(
            a,
            vec![Action::Heard {
                utterance: 1,
                text: "I".into(),
                is_final: false,
            }]
        );
        assert_eq!(p.state, State::Holding);
        let a = p.step(Input::Timer(Timer::Decide), ms(t0, 3900));
        assert_eq!(
            a,
            vec![
                Action::Timer(Timer::Decide, None),
                Action::Resume {
                    reason: ResumeReason::Noise,
                    text: None,
                },
                Action::State(State::Speaking),
            ]
        );
        assert!(!a.iter().any(|a| matches!(
            a,
            Action::Commit | Action::Cancel(_) | Action::Trim { .. } | Action::StopSpeech
        )));
        // The gate is still open: neither more of the utterance's text nor
        // the old timers hold again; the speech goes on.
        for (i, text) in ["I", "I I"].into_iter().enumerate() {
            let a = p.step(
                Input::Text {
                    utterance: 1,
                    text: text.into(),
                    is_final: false,
                },
                ms(t0, 4500 + i as u64 * 500),
            );
            assert!(a.iter().all(|a| matches!(a, Action::Heard { .. })), "{a:?}");
        }
        assert_eq!(p.step(Input::Timer(Timer::Hold), ms(t0, 5400)), vec![]);
        assert_eq!(p.step(Input::Timer(Timer::Decide), ms(t0, 5900)), vec![]);
        assert_eq!(p.state, State::Speaking);
        assert_eq!(p.ledger.sentences[0].status, Status::Playing);
        // Close, reopen: a new candidate is held; a real word commits.
        p.step(Input::Close, ms(t0, 6000));
        let a = p.step(Input::Onset, ms(t0, 6500));
        assert_eq!(
            timer(&a, Timer::Hold),
            Some(Some(Duration::from_millis(400)))
        );
        p.step(Input::Timer(Timer::Hold), ms(t0, 6900));
        assert_eq!(p.state, State::Holding);
        let a = p.step(
            Input::Text {
                utterance: 2,
                text: "no".into(),
                is_final: false,
            },
            ms(t0, 7000),
        );
        assert!(a.contains(&Action::Commit));
        let a = p.commit(None);
        assert!(a.contains(&Action::Interrupted {
            heard: 0,
            dropped: 2,
            text: Some("no".into()),
        }));
        let _ = ids;
    }

    /// FIX-1: the gate's threshold is `barge_in_vad` while the agent speaks
    /// (and holds) and the gate's own default otherwise.
    #[test]
    fn vad_threshold_follows_the_state() {
        let (mut p, t0) = policy(Sink::Device);
        p.cfg.barge_in_vad = 0.7;
        p.step(Input::Onset, t0);
        final_text(&mut p, 0, "Hello.", ms(t0, 500));
        // Listening → Thinking: still the default, no action.
        let a = p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 750));
        assert!(!a.iter().any(|a| matches!(a, Action::VadThreshold(_))));
        p.step(Input::TurnStarted(7), ms(t0, 800));
        // "One." streams at the delta (76 §4.8), "Two." at the close.
        let mut a = p.step(Input::Delta("One. Two.".into()), ms(t0, 1000));
        a.extend(p.step(Input::TurnFinished("end_turn".into()), ms(t0, 1100)));
        assert!(
            a.iter()
                .any(|a| matches!(a, Action::Speak { index: 0, .. })),
            "{a:?}"
        );
        let id = SpeechId::new();
        p.spoken(0, id);
        // Thinking → Speaking: raised.
        let a = p.step(Input::SpeechStarted(id), ms(t0, 1300));
        assert!(a.contains(&Action::VadThreshold(0.7)), "{a:?}");
        // Speaking → Holding → Speaking: unchanged.
        p.step(Input::Onset, ms(t0, 3000));
        let a = p.step(Input::Timer(Timer::Hold), ms(t0, 3400));
        assert!(
            !a.iter().any(|a| matches!(a, Action::VadThreshold(_))),
            "{a:?}"
        );
        let a = p.step(Input::Timer(Timer::Decide), ms(t0, 3900));
        assert!(
            !a.iter().any(|a| matches!(a, Action::VadThreshold(_))),
            "{a:?}"
        );
        // Holding → Listening on a cut-in: back to the default.
        p.step(Input::Close, ms(t0, 4000));
        p.step(Input::Onset, ms(t0, 4500));
        p.step(Input::Timer(Timer::Hold), ms(t0, 4900));
        p.step(
            Input::Text {
                utterance: 2,
                text: "stop".into(),
                is_final: false,
            },
            ms(t0, 5000),
        );
        let a = p.commit(None);
        assert!(
            a.contains(&Action::VadThreshold(voice::vad::Gate::THRESHOLD)),
            "{a:?}"
        );
    }

    #[test]
    fn hold_none_keeps_playing_until_the_decision() {
        let (mut p, t0) = policy(Sink::Device);
        p.cfg.hold = Hold::None;
        speaking(&mut p, t0, &["One."]);
        p.step(Input::Onset, ms(t0, 3000));
        let a = p.step(Input::Timer(Timer::Hold), ms(t0, 3400));
        assert!(!a.contains(&Action::Pause));
        assert_eq!(p.state, State::Holding);
    }

    #[test]
    fn speech_while_thinking_cancels_and_submits_the_new_text() {
        let (mut p, t0) = policy(Sink::Device);
        p.step(Input::Onset, t0);
        p.step(Input::Close, ms(t0, 900));
        final_text(&mut p, 0, "book a table", ms(t0, 1000));
        let a = p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 1700));
        assert_eq!(
            a[0],
            Action::Submit {
                text: "[spoken, 1 s] book a table".into(),
                interrupted: false
            }
        );
        // A noise the VAD opened on while thinking: held, said nothing, dropped —
        // and an empty final is nothing for the frontend either.
        p.step(Input::Onset, ms(t0, 1800));
        assert_eq!(p.step(Input::Timer(Timer::Hold), ms(t0, 2200)), vec![]);
        p.step(Input::Close, ms(t0, 2300));
        let a = final_text(&mut p, 1, "", ms(t0, 2350));
        assert_eq!(a, vec![], "empty final publishes nothing: {a:?}");
        assert_eq!(p.state, State::Thinking);
        // The user goes on before any audio: the cancel waits for the transcript.
        p.step(Input::Onset, ms(t0, 2600));
        assert_eq!(p.step(Input::Timer(Timer::Hold), ms(t0, 3000)), vec![]);
        let a = p.step(
            Input::Text {
                utterance: 2,
                text: "for two".into(),
                is_final: false,
            },
            ms(t0, 3100),
        );
        assert_eq!(
            a[1..],
            [
                Action::StopSpeech,
                Action::Cancel(None),
                Action::State(State::Listening),
                Action::Timer(Timer::EndOfTurn, Some(Duration::from_millis(700))),
            ]
        );
        assert_eq!(
            p.step(Input::TurnFinished("cancelled".into()), ms(t0, 3150)),
            vec![]
        );
        p.step(Input::Close, ms(t0, 3600));
        final_text(&mut p, 2, "for two at eight.", ms(t0, 3700));
        let a = p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 3950));
        assert_eq!(
            a[0],
            Action::Submit {
                text: "[spoken, 1 s] for two at eight.".into(),
                interrupted: false
            }
        );
    }

    #[test]
    fn state_transitions_of_4_2() {
        let (mut p, t0) = policy(Sink::Device);
        assert_eq!(p.state, State::Listening);
        let ids = speaking(&mut p, t0, &["One.", "Two."]);
        // Speaking until the last sentence is done, then Listening.
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 2000),
        );
        assert_eq!(p.state, State::Speaking);
        p.step(Input::SpeechStarted(ids[1]), ms(t0, 2001));
        let a = p.step(
            Input::SpeechFinished {
                speech: ids[1],
                done: true,
            },
            ms(t0, 3000),
        );
        assert_eq!(
            a,
            vec![
                Action::State(State::Listening),
                Action::VadThreshold(voice::vad::Gate::THRESHOLD),
                Action::Window(true),
            ]
        );

        // A tool round: prose before the batch is spoken, the state stays.
        let (mut p, t0) = policy(Sink::Device);
        p.step(Input::Onset, t0);
        final_text(&mut p, 0, "Go.", ms(t0, 500));
        p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 750));
        p.step(Input::Delta("Let me check.".into()), ms(t0, 1000));
        let a = p.step(Input::BlockEnd, ms(t0, 1100));
        assert!(matches!(a[0], Action::Speak { index: 0, .. }));
        assert_eq!(p.state, State::Thinking);
        // A cancel from elsewhere (Esc) with sentences queued: stop, Listening.
        p.spoken(0, ids[0]);
        p.step(Input::SpeechStarted(ids[0]), ms(t0, 1200));
        let a = p.step(Input::TurnFinished("cancelled".into()), ms(t0, 1300));
        assert_eq!(a[0], Action::StopSpeech);
        assert_eq!(p.state, State::Listening);
        assert_eq!(p.ledger.sentences[0].status, Status::Dropped);

        // An empty reply (tools only) goes straight back to Listening.
        let (mut p, t0) = policy(Sink::Device);
        p.step(Input::Onset, t0);
        final_text(&mut p, 0, "Go.", ms(t0, 500));
        p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 750));
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 1000));
        assert_eq!(
            a,
            vec![Action::State(State::Listening), Action::Window(true)]
        );
    }

    /// Speak texts in `actions`, in order.
    fn said(actions: &[Action]) -> Vec<String> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Speak { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// A policy in `Thinking` for turn 7, ready for deltas.
    fn thinking() -> (Policy, Instant) {
        let (mut p, t0) = policy(Sink::Device);
        p.step(Input::Onset, t0);
        final_text(&mut p, 0, "Go.", ms(t0, 500));
        p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 750));
        p.step(Input::TurnStarted(7), ms(t0, 800));
        (p, t0)
    }

    /// `md` in `n`-char deltas: the Speak texts after each delta.
    fn stream(p: &mut Policy, t0: Instant, md: &str, n: usize) -> Vec<Vec<String>> {
        let chars: Vec<char> = md.chars().collect();
        chars
            .chunks(n)
            .enumerate()
            .map(|(i, c)| said(&p.step(Input::Delta(c.iter().collect()), ms(t0, 1000 + i as u64))))
            .collect()
    }

    /// 76 §4.8: an open paragraph is spoken sentence by sentence as it streams;
    /// its last fragment at the close; a committed paragraph as before.
    #[test]
    fn a_paragraph_is_spoken_sentence_by_sentence_as_it_streams() {
        let (mut p, t0) = thinking();
        let a = p.step(Input::Delta("First one. Sti".into()), ms(t0, 1000));
        assert_eq!(
            a,
            vec![Action::Speak {
                index: 0,
                text: "First one.".into()
            }]
        );
        let a = p.step(Input::Delta("ll first. La".into()), ms(t0, 1100));
        assert_eq!(
            a,
            vec![Action::Speak {
                index: 1,
                text: "Still first.".into()
            }]
        );
        assert!(p.step(Input::Delta("st".into()), ms(t0, 1200)).is_empty());
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 1500));
        assert!(a.contains(&Action::Speak {
            index: 2,
            text: "Last.".into()
        }));
        // The ledger holds each sentence once, in order: echo rejection knows them all.
        let texts: Vec<&str> = p.ledger.sentences.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["First one.", "Still first.", "Last."]);

        // A paragraph that closes inside one delta: its rest at the commit, no repeat.
        let (mut p, t0) = thinking();
        assert_eq!(
            said(&p.step(Input::Delta("One. Tw".into()), ms(t0, 1000))),
            vec!["One."]
        );
        let a = p.step(Input::Delta("o.\n\nSecond".into()), ms(t0, 1100));
        assert_eq!(
            a,
            vec![Action::Speak {
                index: 1,
                text: "Two.".into()
            }]
        );
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 1500));
        assert!(a.contains(&Action::Speak {
            index: 2,
            text: "Second.".into()
        }));
    }

    /// (a) 3-char deltas: each sentence at the delta that brings the
    /// whitespace after its terminal punctuation, not one delta before.
    #[test]
    fn three_char_deltas_release_each_sentence_at_its_boundary() {
        let md = "The build is green. Two tests were skipped! Is that fine? Done";
        let (mut p, t0) = thinking();
        let steps = stream(&mut p, t0, md, 3);
        let mut expected = vec![Vec::<String>::new(); steps.len()];
        for s in [
            "The build is green.",
            "Two tests were skipped!",
            "Is that fine?",
        ] {
            // The whitespace after the sentence is char `end`; it arrives in delta `end / 3`.
            let end = md.find(s).expect("in md") + s.len();
            expected[end / 3].push(s.into());
        }
        assert_eq!(steps, expected);
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 2000));
        assert_eq!(said(&a), vec!["Done."]);
    }

    /// (b) the shared splitter keeps abbreviations and decimals whole; its
    /// known misses (unlisted abbreviations, initials) only move a boundary.
    #[test]
    fn abbreviations_and_decimals_do_not_split() {
        let md = "Dr. Smith measured 3.5 s, e.g. on the second run. Then it stopped.";
        let (mut p, t0) = thinking();
        let steps: Vec<String> = stream(&mut p, t0, md, 3).into_iter().flatten().collect();
        assert_eq!(
            steps,
            vec!["Dr. Smith measured 3.5 s, e.g. on the second run."]
        );
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 2000));
        assert_eq!(said(&a), vec!["Then it stopped."]);
        assert_eq!(
            sentences("See (i.e. here) vs. there. Ok."),
            vec!["See (i.e. here) vs. there.", "Ok."]
        );
        // Known misses, pinned so a change is deliberate.
        assert_eq!(sentences("Ask J. Smith."), vec!["Ask J.", "Smith."]);
        assert_eq!(sentences("Main St. Next."), vec!["Main St. Next."]);
    }

    /// (c) only prose streams: a list, a heading, a table or a quote waits for its close.
    #[test]
    fn blocks_that_are_not_prose_are_not_streamed() {
        for md in [
            "1. First. Second.\n2. Third. ",
            "- First. Second.\n- Third. ",
            "# A heading. More words ",
            "> Quoted. Still quoted. ",
            "| a. b | c. d |\n|---|---|\n",
        ] {
            let (mut p, t0) = thinking();
            let steps: Vec<String> = stream(&mut p, t0, md, 3).into_iter().flatten().collect();
            assert!(steps.is_empty(), "{md:?} streamed {steps:?}");
            let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 2000));
            assert!(!said(&a).is_empty(), "{md:?} not spoken at the close");
        }
        // A paragraph that a list then interrupts: its sentences stream, the list waits.
        let (mut p, t0) = thinking();
        let steps: Vec<String> = stream(&mut p, t0, "Here. Two:\n- a. b. ", 3)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(steps, vec!["Here.", "Two:"]);
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 2000));
        assert_eq!(said(&a), vec!["a.", "b."]);
        // Half-arrived emphasis holds until it balances.
        let (mut p, t0) = thinking();
        assert!(
            p.step(Input::Delta("**Bold. still".into()), ms(t0, 1000))
                .is_empty()
        );
        let a = p.step(Input::Delta(" bold.** Plain. ".into()), ms(t0, 1100));
        assert_eq!(said(&a), vec!["Bold.", "still bold.", "Plain."]);
    }

    /// (d) barge-in while the paragraph still streams: `keep` is the heard
    /// prefix, the queued sentence is dropped, the unspoken rest never speaks.
    #[test]
    fn barge_in_mid_stream_keeps_heard_sentences_and_drops_the_rest() {
        let (mut p, t0) = thinking();
        let a = p.step(Input::Delta("One. Two. Thr".into()), ms(t0, 1000));
        let ids: Vec<SpeechId> = a
            .iter()
            .filter_map(|a| match a {
                Action::Speak { index, .. } => {
                    let id = SpeechId::new();
                    p.spoken(*index, id);
                    Some(id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), 2);
        p.step(Input::SpeechStarted(ids[0]), ms(t0, 1100));
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 1600),
        );
        p.step(Input::SpeechStarted(ids[1]), ms(t0, 1601));
        let a = p.commit(Some(Played {
            id: Some(ids[1]),
            seq: 2,
            samples: 0,
        }));
        assert_eq!(a[1], Action::Cancel(Some("One.".into())));
        assert!(a.contains(&Action::Interrupted {
            heard: 1,
            dropped: 1,
            text: None
        }));
        assert_eq!(p.ledger.sentences[1].status, Status::Dropped);
        // The cancelled turn's last deltas and its `TurnFinished` say nothing.
        assert!(said(&p.step(Input::Delta("ee. Four. ".into()), ms(t0, 1700))).is_empty());
        assert_eq!(
            p.step(Input::TurnFinished("interrupted".into()), ms(t0, 1800)),
            vec![]
        );
        assert_eq!(p.ledger.sentences.len(), 2);
    }

    /// 76 §7 post-turn case: the commit chooses `Trim` for a finished turn
    /// and `Cancel { keep }` for a running one, from the ledger alone.
    #[test]
    fn barge_in_trims_a_finished_turn_and_cancels_a_running_one() {
        // Running: the paragraph closed and is being spoken, no `TurnFinished` yet.
        let (mut p, t0) = policy(Sink::Device);
        p.step(Input::Onset, t0);
        final_text(&mut p, 0, "Go.", ms(t0, 500));
        p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 750));
        p.step(Input::TurnStarted(7), ms(t0, 800));
        let a = p.step(Input::Delta("One. Two.\n\nThree".into()), ms(t0, 1000));
        let ids: Vec<SpeechId> = a
            .iter()
            .filter_map(|a| match a {
                Action::Speak { index, .. } => {
                    let id = SpeechId::new();
                    p.spoken(*index, id);
                    Some(id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), 2);
        p.step(Input::SpeechStarted(ids[0]), ms(t0, 1300));
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 2000),
        );
        p.step(Input::SpeechStarted(ids[1]), ms(t0, 2001));
        let a = p.commit(Some(Played {
            id: Some(ids[1]),
            seq: 2,
            samples: 0,
        }));
        assert_eq!(a[1], Action::Cancel(Some("One.".into())));
        // Our own cancel's `TurnFinished` is not news.
        assert_eq!(
            p.step(Input::TurnFinished("interrupted".into()), ms(t0, 2100)),
            vec![]
        );

        // Finished: `speaking` feeds `TurnFinished` before the first sentence
        // plays (a short reply) — the reply is already in history in full.
        let (mut p, t0) = policy(Sink::Device);
        let ids = speaking(&mut p, t0, &["One.", "Two.", "Three."]);
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 2000),
        );
        p.step(Input::SpeechStarted(ids[1]), ms(t0, 2001));
        let a = p.commit(Some(Played {
            id: Some(ids[1]),
            seq: 2,
            samples: 0,
        }));
        assert_eq!(
            a[1],
            Action::Trim {
                turn: 7,
                keep: "One.".into()
            }
        );
        assert!(!p.cancelled, "no TurnFinished follows a trim");
        assert!(p.interrupted);
    }

    #[test]
    fn typed_turn_is_spoken_and_noise_does_not_age_the_clock() {
        let (mut p, t0) = policy(Sink::Device);
        // Noise the VAD opened on, then silence: the turn clock restarts.
        p.step(Input::Onset, t0);
        p.step(Input::Close, ms(t0, 400));
        final_text(&mut p, 0, "", ms(t0, 450));
        p.step(Input::Onset, ms(t0, 30_000));
        p.step(Input::Close, ms(t0, 31_000));
        final_text(&mut p, 1, "Hello.", ms(t0, 31_100));
        let a = p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 31_350));
        assert_eq!(
            a[0],
            Action::Submit {
                text: "[spoken, 1 s] Hello.".into(),
                interrupted: false
            }
        );
        // A turn typed in the transcript during the talk is spoken with barge-in.
        let (mut p, t0) = policy(Sink::Device);
        assert_eq!(
            p.step(Input::TurnStarted(3), t0),
            vec![Action::State(State::Thinking), Action::Window(false)]
        );
        p.step(Input::Delta("Typed.".into()), ms(t0, 100));
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 200));
        assert!(matches!(a[0], Action::Speak { index: 0, .. }));
        assert_eq!(p.state, State::Thinking);
    }

    /// `Window` actions in `actions`, in order.
    fn windows(actions: &[Action]) -> Vec<bool> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Window(open) => Some(*open),
                _ => None,
            })
            .collect()
    }

    /// Speak `md` (one delta) and report its first sentence started.
    fn playing(p: &mut Policy, t0: Instant, md: &str) -> SpeechId {
        let a = p.step(Input::Delta(md.into()), ms(t0, 1000));
        let index = a
            .iter()
            .find_map(|a| match a {
                Action::Speak { index, .. } => Some(*index),
                _ => None,
            })
            .expect("a sentence");
        let id = SpeechId::new();
        p.spoken(index, id);
        p.step(Input::SpeechStarted(id), ms(t0, 1100));
        id
    }

    /// 145 P1: `Thinking` + `Tools(1)` → `Working`; `Tools(0)` → `Thinking`;
    /// `SpeechStarted` while `Working` → `Speaking`. Sentences still queued
    /// keep `Thinking`; once the narration is heard out with a call still
    /// running, `Working` (a remark then steers, 145 §0.2).
    #[test]
    fn p1_tools_move_thinking_to_working_and_back() {
        let (mut p, t0) = thinking();
        assert_eq!(
            p.step(Input::Tools(1), ms(t0, 900)),
            vec![Action::State(State::Working)]
        );
        assert_eq!(p.step(Input::Tools(2), ms(t0, 950)), vec![]);
        assert_eq!(
            p.step(Input::Tools(0), ms(t0, 1000)),
            vec![Action::State(State::Thinking)]
        );
        p.step(Input::Tools(1), ms(t0, 1050));
        assert_eq!(p.state, State::Working);
        playing(&mut p, t0, "Checking. ");
        assert_eq!(p.state, State::Speaking);
        assert_eq!(p.step(Input::Tools(0), ms(t0, 1200)), vec![]);
        // Queued but not yet playing: no `Working`; heard out under the call: `Working`.
        let (mut p, t0) = thinking();
        p.step(Input::Delta("One. ".into()), ms(t0, 1000));
        assert_eq!(p.step(Input::Tools(1), ms(t0, 1100)), vec![]);
        assert_eq!(p.state, State::Thinking);
        let id = SpeechId::new();
        p.spoken(0, id);
        p.step(Input::SpeechStarted(id), ms(t0, 1200));
        assert_eq!(p.state, State::Speaking);
        let a = p.step(
            Input::SpeechFinished {
                speech: id,
                done: true,
            },
            ms(t0, 1800),
        );
        assert_eq!(
            a,
            vec![
                Action::State(State::Working),
                Action::VadThreshold(voice::vad::Gate::THRESHOLD)
            ]
        );
        // The turn ends with the call still counted (a `Finished` lost): listening, not working.
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 2000));
        assert!(a.contains(&Action::State(State::Listening)));
    }

    /// 145 P2: an utterance committed while `Working` → exactly one `Steer`,
    /// no `Cancel`, no `Submit`, state unchanged; backchannels and coughs are nothing.
    #[test]
    fn p2_speech_while_working_steers_into_the_running_turn() {
        let (mut p, t0) = thinking();
        p.step(Input::Tools(1), ms(t0, 900));
        let a = p.step(Input::Onset, ms(t0, 2000));
        assert_eq!(
            timer(&a, Timer::Hold),
            Some(Some(Duration::from_millis(400)))
        );
        assert_eq!(p.step(Input::Timer(Timer::Hold), ms(t0, 2400)), vec![]);
        let a = p.step(
            Input::Text {
                utterance: 1,
                text: "also check".into(),
                is_final: false,
            },
            ms(t0, 2500),
        );
        assert!(a.iter().all(|a| matches!(a, Action::Heard { .. })), "{a:?}");
        p.step(Input::Close, ms(t0, 3000));
        let a = final_text(&mut p, 1, "also check the logs.", ms(t0, 3100));
        assert_eq!(
            a,
            vec![
                Action::Heard {
                    utterance: 1,
                    text: "also check the logs.".into(),
                    is_final: true,
                },
                Action::Steer("[spoken, 2 s] also check the logs.".into()),
            ]
        );
        assert_eq!(p.state, State::Working);
        assert!(p.pending.is_empty());
        // A backchannel while working is not a remark.
        p.step(Input::Onset, ms(t0, 4000));
        p.step(Input::Timer(Timer::Hold), ms(t0, 4400));
        p.step(Input::Close, ms(t0, 4500));
        let a = final_text(&mut p, 2, "Okay.", ms(t0, 4600));
        assert!(a.iter().all(|a| matches!(a, Action::Heard { .. })), "{a:?}");
        // Shorter than the hold: a cough.
        p.step(Input::Onset, ms(t0, 5000));
        p.step(Input::Close, ms(t0, 5200));
        let a = final_text(&mut p, 3, "hm no wait", ms(t0, 5300));
        assert!(a.iter().all(|a| matches!(a, Action::Heard { .. })), "{a:?}");
        assert_eq!(p.state, State::Working);
        // The batch returns and the turn ends: back to listening, nothing pending.
        p.step(Input::Tools(0), ms(t0, 6000));
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 6100));
        assert!(a.contains(&Action::State(State::Listening)));
        assert!(timer(&a, Timer::EndOfTurn).is_none());
    }

    /// 145 P3: `Thinking` keeps 76 §0.9 — `Cancel(None)`, then the new text
    /// is submitted on its own (`speech_while_thinking_cancels_and_submits_the_new_text`
    /// has the long form); `Tools(0)` beforehand changes nothing.
    #[test]
    fn p3_speech_while_thinking_still_cancels() {
        let (mut p, t0) = thinking();
        p.step(Input::Tools(0), ms(t0, 900));
        p.step(Input::Onset, ms(t0, 2000));
        p.step(Input::Timer(Timer::Hold), ms(t0, 2400));
        let a = p.step(
            Input::Text {
                utterance: 1,
                text: "for two".into(),
                is_final: false,
            },
            ms(t0, 2500),
        );
        assert_eq!(
            a[1..],
            [
                Action::StopSpeech,
                Action::Cancel(None),
                Action::State(State::Listening),
                Action::Timer(Timer::EndOfTurn, Some(Duration::from_millis(700))),
            ]
        );
        assert!(!a.iter().any(|a| matches!(a, Action::Steer(_))));
        p.step(Input::Close, ms(t0, 3000));
        final_text(&mut p, 1, "for two at eight.", ms(t0, 3100));
        let a = p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 3350));
        assert!(matches!(a[0], Action::Submit { .. }));
    }

    /// 145 P4: a barge-in while `Speaking` with a tool call outstanding is the
    /// five cuts of 76 §4.5, not a steer.
    #[test]
    fn p4_barge_in_while_speaking_with_tools_running_is_the_five_cuts() {
        let (mut p, t0) = thinking();
        let id = playing(&mut p, t0, "Let me check. ");
        p.step(Input::BlockEnd, ms(t0, 1200));
        assert_eq!(p.step(Input::Tools(1), ms(t0, 1300)), vec![]);
        assert_eq!(p.state, State::Speaking);
        p.step(Input::Onset, ms(t0, 2000));
        let a = p.step(Input::Timer(Timer::Hold), ms(t0, 2400));
        assert_eq!(a[0], Action::Pause);
        assert_eq!(p.state, State::Holding);
        let a = p.step(
            Input::Text {
                utterance: 1,
                text: "no stop".into(),
                is_final: false,
            },
            ms(t0, 2500),
        );
        assert!(a.contains(&Action::Commit));
        let a = p.commit(Some(Played {
            id: Some(id),
            seq: 1,
            samples: 0,
        }));
        assert_eq!(a[0], Action::StopSpeech);
        assert_eq!(a[1], Action::Cancel(Some(String::new())));
        assert!(a.contains(&Action::Interrupted {
            heard: 0,
            dropped: 1,
            text: Some("no stop".into()),
        }));
        assert!(a.contains(&Action::State(State::Listening)));
        assert!(!a.iter().any(|a| matches!(a, Action::Steer(_))));
    }

    /// 145 P5: the window closes on `Onset`, stays closed from `Submit` until
    /// `maybe_listen`, reopens after a backchannel resume once the speech is
    /// heard out, and is emitted only on change.
    #[test]
    fn p5_window_follows_the_user_the_speech_and_the_turn() {
        let (mut p, t0) = policy(Sink::Device);
        assert_eq!(p.start(), vec![Action::Window(false), Action::Window(true)]);
        let mut seen = Vec::new();
        seen.extend(windows(&p.step(Input::Onset, t0)));
        assert_eq!(seen, vec![false]);
        seen.extend(windows(&p.step(Input::Close, ms(t0, 500))));
        seen.extend(windows(&final_text(&mut p, 0, "Hello.", ms(t0, 600))));
        seen.extend(windows(
            &p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 850)),
        ));
        seen.extend(windows(&p.step(Input::TurnStarted(7), ms(t0, 900))));
        let id = playing(&mut p, t0, "One. ");
        seen.extend(windows(
            &p.step(Input::TurnFinished("end_turn".into()), ms(t0, 1200)),
        ));
        assert_eq!(seen, vec![false], "closed from Submit until maybe_listen");
        let a = p.step(
            Input::SpeechFinished {
                speech: id,
                done: true,
            },
            ms(t0, 1500),
        );
        assert_eq!(
            a,
            vec![
                Action::State(State::Listening),
                Action::VadThreshold(voice::vad::Gate::THRESHOLD),
                Action::Window(true),
            ]
        );
        // A backchannel during the next reply: closed by the turn, open again
        // only once the resumed speech has been heard out.
        let t1 = ms(t0, 10_000);
        let ids = speaking(&mut p, t1, &["One.", "Two."]);
        let mut seen = Vec::new();
        seen.extend(windows(&p.step(Input::Onset, ms(t1, 3000))));
        seen.extend(windows(&p.step(Input::Timer(Timer::Hold), ms(t1, 3400))));
        let a = p.step(
            Input::Text {
                utterance: 1,
                text: "Mhm.".into(),
                is_final: false,
            },
            ms(t1, 3500),
        );
        assert!(a.iter().any(|a| matches!(a, Action::Resume { .. })));
        seen.extend(windows(&a));
        p.step(Input::Close, ms(t1, 3600));
        seen.extend(windows(&final_text(&mut p, 1, "Mhm.", ms(t1, 3700))));
        seen.extend(windows(&p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t1, 4000),
        )));
        seen.extend(windows(&p.step(Input::SpeechStarted(ids[1]), ms(t1, 4001))));
        assert_eq!(
            seen,
            Vec::<bool>::new(),
            "nothing reopens while speech is queued or playing"
        );
        let a = p.step(
            Input::SpeechFinished {
                speech: ids[1],
                done: true,
            },
            ms(t1, 5000),
        );
        assert_eq!(windows(&a), vec![true]);
    }

    /// 145 P6: an approval is announced as harness speech — one `Speak` with
    /// `harness: true`, one `Announced` — and a barge-in afterwards computes
    /// `keep` without it.
    #[test]
    fn p6_approval_is_announced_and_never_kept() {
        let (mut p, t0) = thinking();
        p.step(Input::Tools(1), ms(t0, 900));
        let line = "Waiting for your approval to run shell: git push.";
        let a = p.step(Input::Approval("shell: git push".into()), ms(t0, 1000));
        assert_eq!(
            a,
            vec![
                Action::Speak {
                    index: 0,
                    text: line.into()
                },
                Action::Announced(line.into()),
            ]
        );
        assert!(p.ledger.sentences[0].harness);
        let id = SpeechId::new();
        p.spoken(0, id);
        p.step(Input::SpeechStarted(id), ms(t0, 1100));
        assert_eq!(p.state, State::Speaking);
        p.step(
            Input::SpeechFinished {
                speech: id,
                done: true,
            },
            ms(t0, 2000),
        );
        // The model goes on; the user cuts in while its sentence plays.
        let a = p.step(Input::Delta("Pushing now. ".into()), ms(t0, 2100));
        assert_eq!(said(&a), vec!["Pushing now."]);
        assert!(!p.ledger.sentences[1].harness);
        let id1 = SpeechId::new();
        p.spoken(1, id1);
        p.step(Input::SpeechStarted(id1), ms(t0, 2200));
        let a = p.commit(Some(Played {
            id: Some(id1),
            seq: 1,
            samples: 0,
        }));
        assert_eq!(a[1], Action::Cancel(Some(String::new())));
        assert!(a.contains(&Action::Interrupted {
            heard: 1,
            dropped: 1,
            text: None,
        }));
        // Snake_case in the summary is read with spaces.
        let (mut p, t0) = thinking();
        let a = p.step(Input::Approval("secret_request".into()), ms(t0, 1000));
        assert_eq!(
            a.last(),
            Some(&Action::Announced(
                "Waiting for your approval to run secret request.".into()
            ))
        );
    }

    /// 145 P7: the envelope guard — a harness tag is never spoken (stays in
    /// the transcript), snake_case is read with spaces, ordinary words that
    /// happen to be tag names are untouched.
    #[test]
    fn p7_envelope_guard() {
        assert_eq!(guard("<job_result id=\"j1\">done</job_result>"), None);
        assert_eq!(guard("Done, see </message>."), None);
        assert_eq!(guard("<reminder>"), None);
        assert_eq!(
            guard("<nudge>2 reminders pending: r9 (fires 15:42, \"check gate\").</nudge>"),
            None
        );
        assert_eq!(
            guard("I will nudge the release manager.").as_deref(),
            Some("I will nudge the release manager.")
        );
        assert_eq!(
            guard("I ran search_web.").as_deref(),
            Some("I ran search web.")
        );
        assert_eq!(
            guard("The message arrived until noon; <messages> and a_B stay.").as_deref(),
            Some("The message arrived until noon; <messages> and a_B stay.")
        );
        assert_eq!(
            guard("__init__ and run_all_tests").as_deref(),
            Some("__init__ and run all tests")
        );
        // Through the policy: the HTML block says nothing; a tag quoted in a
        // code span reaches the guard and is dropped; the identifier is spaced.
        let (mut p, t0) = thinking();
        p.step(
            Input::Delta("<job_result id=\"j1\">done</job_result>".into()),
            ms(t0, 1000),
        );
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 1100));
        assert!(said(&a).is_empty(), "{a:?}");
        let (mut p, t0) = thinking();
        p.step(
            Input::Delta("It came back as `<job_result>`. ".into()),
            ms(t0, 1000),
        );
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 1100));
        assert!(said(&a).is_empty(), "{a:?}");
        assert!(p.ledger.sentences.is_empty());
        let (mut p, t0) = thinking();
        p.step(Input::Delta("I ran search_web. ".into()), ms(t0, 1000));
        let a = p.step(Input::TurnFinished("end_turn".into()), ms(t0, 1100));
        assert_eq!(said(&a), vec!["I ran search web."]);
    }

    /// 145 P8: nothing is re-spoken after `Interrupted`; late `Delta`s after
    /// our `Cancel` stay unspoken, and the next turn's ledger starts clean.
    #[test]
    fn p8_nothing_is_respoken_after_an_interruption() {
        let (mut p, t0) = thinking();
        let id = playing(&mut p, t0, "One. Two. Thr");
        assert_eq!(p.ledger.sentences.len(), 2);
        let a = p.commit(Some(Played {
            id: Some(id),
            seq: 0,
            samples: 0,
        }));
        assert_eq!(a[1], Action::Cancel(Some(String::new())));
        assert!(
            p.ledger
                .sentences
                .iter()
                .all(|s| s.status == Status::Dropped)
        );
        assert!(said(&p.step(Input::Delta("ee. Four. ".into()), ms(t0, 1700))).is_empty());
        assert!(said(&p.step(Input::BlockEnd, ms(t0, 1750))).is_empty());
        assert_eq!(
            p.step(Input::TurnFinished("interrupted".into()), ms(t0, 1800)),
            vec![]
        );
        assert_eq!(p.ledger.sentences.len(), 2);
        // The next turn speaks from index 0 and sees none of the old sentences.
        p.step(Input::Close, ms(t0, 2000));
        final_text(&mut p, 1, "Again.", ms(t0, 2100));
        p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 2350));
        p.step(Input::TurnStarted(8), ms(t0, 2400));
        let a = p.step(Input::Delta("Fresh. ".into()), ms(t0, 2500));
        assert_eq!(
            a,
            vec![Action::Speak {
                index: 0,
                text: "Fresh.".into()
            }]
        );
        assert_eq!(p.ledger.sentences.len(), 1);
    }

    #[test]
    fn client_sink_stays_speaking_until_the_client_played_the_last_packet() {
        let (mut p, t0) = policy(Sink::Client);
        assert_eq!(p.start(), vec![Action::Window(false), Action::Window(true)]);
        let ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        for seq in 0..10 {
            p.step(
                Input::Packet {
                    speech: ids[0],
                    seq,
                },
                ms(t0, 1310 + u64::from(seq) * 10),
            );
        }
        // Synthesis finished publishing every sample and TurnFinished already ran,
        // but the client speaker has not yet confirmed playing packet 9.
        let a = p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 1500),
        );
        assert_eq!(p.state, State::Speaking);
        assert_eq!(p.threshold(), p.cfg.barge_in_vad);
        assert!(
            !p.window,
            "harness window must stay closed while client plays"
        );
        assert_eq!(
            timer(&a, Timer::PlaybackTimeout),
            Some(Some(Duration::from_millis(2800)))
        );

        // Partial playback report does not end Speaking.
        let a = p.step(
            Input::PlayedSeq {
                seq: 4,
                speech: Some(ids[0]),
            },
            ms(t0, 1900),
        );
        assert_eq!(p.state, State::Speaking);
        assert!(a.is_empty(), "{a:?}");

        // A report for an unknown / stale utterance does not end Speaking.
        let a = p.step(
            Input::PlayedSeq {
                seq: 9,
                speech: Some(SpeechId::new()),
            },
            ms(t0, 2000),
        );
        assert_eq!(p.state, State::Speaking);
        assert!(a.is_empty(), "{a:?}");

        // Last packet confirmed played for this speech: leave Speaking, restore
        // VAD threshold, cancel timeout, and reopen the harness window.
        let a = p.step(
            Input::PlayedSeq {
                seq: 9,
                speech: Some(ids[0]),
            },
            ms(t0, 2200),
        );
        assert_eq!(p.state, State::Listening);
        assert_eq!(p.ledger.heard(Sink::Client, None), 1);
        assert_eq!(timer(&a, Timer::PlaybackTimeout), Some(None));
        assert!(a.contains(&Action::State(State::Listening)), "{a:?}");
        assert!(
            a.contains(&Action::VadThreshold(voice::vad::Gate::THRESHOLD)),
            "{a:?}"
        );
        assert!(a.contains(&Action::Window(true)), "{a:?}");
    }

    #[test]
    fn echo_of_a_sentence_still_playing_is_not_submitted() {
        let (mut p, t0) = policy(Sink::Client);
        let sentence = "Let me check the release build quickly.";
        let ids = speaking(&mut p, t0, &[sentence]);
        for seq in 0..10 {
            p.step(
                Input::Packet {
                    speech: ids[0],
                    seq,
                },
                ms(t0, 1310 + u64::from(seq) * 10),
            );
        }
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 1500),
        );
        assert_eq!(p.state, State::Speaking);

        // Echo heard while the sentence is still playing on the client: fire Hold so
        // the candidate reaches stage 2 (decide -> is_echo_at) instead of being
        // dropped as shorter than barge_in_min_ms.
        let mut actions = Vec::new();
        actions.extend(p.step(Input::Onset, ms(t0, 1700)));
        actions.extend(p.step(Input::Timer(Timer::Hold), ms(t0, 2100)));
        assert_eq!(p.state, State::Holding);
        let text_actions = final_text(&mut p, 1, sentence, ms(t0, 2150));
        if text_actions.contains(&Action::Commit) {
            actions.extend(text_actions);
            actions.extend(p.commit(None));
        } else {
            actions.extend(text_actions);
        }
        actions.extend(p.step(Input::Close, ms(t0, 2200)));
        actions.extend(p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 2250)));
        assert!(
            actions.contains(&Action::Resume {
                reason: ResumeReason::Echo,
                text: Some(sentence.into()),
            }),
            "echo while playing must be rejected by the echo check: {actions:?}"
        );
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, Action::Commit | Action::Submit { .. })),
            "echo while playing must not commit or submit: {actions:?}"
        );
        assert_eq!(p.state, State::Speaking);

        // Client finishes playback -> Listening, but room echo within ECHO_TAIL
        // (even slightly misheard by STT) is still dropped before Submit.
        p.step(
            Input::PlayedSeq {
                seq: 9,
                speech: Some(ids[0]),
            },
            ms(t0, 2300),
        );
        assert_eq!(p.state, State::Listening);

        let mut tail_actions = Vec::new();
        tail_actions.extend(p.step(Input::Onset, ms(t0, 2500)));
        tail_actions.extend(p.step(Input::Close, ms(t0, 2800)));
        tail_actions.extend(final_text(
            &mut p,
            2,
            "Let me check the release bill quickly.",
            ms(t0, 2900),
        ));
        tail_actions.extend(p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 3200)));
        assert!(
            !tail_actions
                .iter()
                .any(|a| matches!(a, Action::Submit { .. })),
            "echo within tail window must not submit: {tail_actions:?}"
        );
        assert_eq!(p.state, State::Listening);

        // Once ECHO_TAIL has elapsed, the user repeating the same phrase submits normally.
        p.step(Input::Onset, ms(t0, 4000));
        p.step(Input::Close, ms(t0, 4500));
        final_text(&mut p, 3, sentence, ms(t0, 4600));
        let a = p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 4900));
        assert!(
            a.iter().any(|a| matches!(a, Action::Submit { .. })),
            "speech after echo tail should submit: {a:?}"
        );
    }

    #[test]
    fn echo_while_thinking_does_not_cancel() {
        let (mut p, t0) = policy(Sink::Client);
        p.step(Input::Onset, t0);
        final_text(&mut p, 0, "Check the release build.", ms(t0, 500));
        p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 750));
        p.step(Input::TurnStarted(7), ms(t0, 800));
        let a = p.step(
            Input::Delta("Let me check the release build quickly. ".into()),
            ms(t0, 1000),
        );
        let id = SpeechId::new();
        assert!(matches!(a[0], Action::Speak { index: 0, .. }));
        p.spoken(0, id);
        p.step(Input::SpeechStarted(id), ms(t0, 1100));
        for seq in 0..10 {
            p.step(
                Input::Packet { speech: id, seq },
                ms(t0, 1110 + u64::from(seq) * 10),
            );
        }
        p.step(
            Input::SpeechFinished {
                speech: id,
                done: true,
            },
            ms(t0, 1300),
        );
        // Tool starts while client still plays -> stays Speaking until PlayedSeq.
        p.step(Input::Tools(1), ms(t0, 1350));
        assert_eq!(p.state, State::Speaking);
        p.step(
            Input::PlayedSeq {
                seq: 9,
                speech: Some(id),
            },
            ms(t0, 2000),
        );
        assert_eq!(p.state, State::Working);
        // Tool finishes -> Thinking, still inside ECHO_TAIL.
        p.step(Input::Tools(0), ms(t0, 2200));
        assert_eq!(p.state, State::Thinking);

        // Room echo arrives while Thinking: must not send StopSpeech or Cancel.
        let mut actions = Vec::new();
        actions.extend(p.step(Input::Onset, ms(t0, 2400)));
        actions.extend(p.step(Input::Timer(Timer::Hold), ms(t0, 2800)));
        actions.extend(p.step(
            Input::Text {
                utterance: 1,
                text: "Let me check the release bill quickly.".into(),
                is_final: false,
            },
            ms(t0, 2900),
        ));
        actions.extend(p.step(Input::Close, ms(t0, 3000)));
        actions.extend(final_text(
            &mut p,
            1,
            "Let me check the release bill quickly.",
            ms(t0, 3050),
        ));
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, Action::StopSpeech | Action::Cancel(_))),
            "echo while thinking must not cancel: {actions:?}"
        );
        assert_eq!(p.state, State::Thinking);

        // Real user speech while Thinking still cancels normally.
        p.step(Input::Onset, ms(t0, 3100));
        p.step(Input::Timer(Timer::Hold), ms(t0, 3500));
        let a = p.step(
            Input::Text {
                utterance: 2,
                text: "actually check staging instead".into(),
                is_final: false,
            },
            ms(t0, 3600),
        );
        assert!(a.contains(&Action::StopSpeech), "{a:?}");
        assert!(a.contains(&Action::Cancel(None)), "{a:?}");
        assert_eq!(p.state, State::Listening);
    }

    #[test]
    fn client_sink_speaking_times_out_without_a_played_report() {
        let (mut p, t0) = policy(Sink::Client);
        assert_eq!(p.start(), vec![Action::Window(false), Action::Window(true)]);
        let ids = speaking(&mut p, t0, &["One two three."]);
        // 10 packets * 1920 samples / 24_000 Hz = 800 ms audio + 2000 ms grace = 2800 ms.
        for seq in 0..10 {
            p.step(
                Input::Packet {
                    speech: ids[0],
                    seq,
                },
                ms(t0, 1310 + u64::from(seq) * 10),
            );
        }
        let a = p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 1500),
        );
        assert_eq!(p.state, State::Speaking);
        assert_eq!(
            timer(&a, Timer::PlaybackTimeout),
            Some(Some(Duration::from_millis(2800)))
        );

        // No PlayedSeq arrives; when PlaybackTimeout fires, Speaking releases to Listening.
        let a = p.step(Input::Timer(Timer::PlaybackTimeout), ms(t0, 4300));
        assert_eq!(p.state, State::Listening);
        assert_eq!(p.ledger.heard(Sink::Client, None), 1);
        assert!(a.contains(&Action::State(State::Listening)), "{a:?}");
        assert!(
            a.contains(&Action::VadThreshold(voice::vad::Gate::THRESHOLD)),
            "{a:?}"
        );
        assert!(a.contains(&Action::Window(true)), "{a:?}");
    }

    #[test]
    fn client_sink_echo_tracks_sentence_being_heard_when_synthesis_runs_ahead() {
        let (mut p, t0) = policy(Sink::Client);
        let ids = speaking(
            &mut p,
            t0,
            &[
                "Alpha release build looks clean.",
                "Beta staging checks passed.",
                "Gamma deploy is ready.",
            ],
        );
        // Synthesis races ahead and publishes all three sentences before the
        // client finishes playing the first one.
        for (idx, (id, packets)) in ids.iter().zip([10u32, 5, 4]).enumerate() {
            if idx > 0 {
                p.step(Input::SpeechStarted(*id), ms(t0, 1400 + idx as u64 * 100));
            }
            for seq in 0..packets {
                p.step(
                    Input::Packet { speech: *id, seq },
                    ms(t0, 1410 + idx as u64 * 100 + u64::from(seq)),
                );
            }
            p.step(
                Input::SpeechFinished {
                    speech: *id,
                    done: true,
                },
                ms(t0, 1450 + idx as u64 * 100),
            );
        }
        assert_eq!(p.state, State::Speaking);
        // Even though sentences 1 and 2 are already synthesised, sentence 0 is
        // still being heard on the client, so its echo is still recognised.
        assert_eq!(
            p.classify_at("Alpha release build looks clean", ms(t0, 1800)),
            Some(ResumeReason::Echo)
        );
        // Client finishes sentence 0 -> PlaybackTimeout re-arms for sentence 1 (5 * 80 ms + 2000 ms).
        let a = p.step(
            Input::PlayedSeq {
                seq: 9,
                speech: Some(ids[0]),
            },
            ms(t0, 2200),
        );
        assert_eq!(p.state, State::Speaking);
        assert_eq!(
            timer(&a, Timer::PlaybackTimeout),
            Some(Some(Duration::from_millis(2400)))
        );
        // Client jumps straight to the last packet of sentence 2: FIFO marks 1 & 2 played.
        let a = p.step(
            Input::PlayedSeq {
                seq: 3,
                speech: Some(ids[2]),
            },
            ms(t0, 3000),
        );
        assert_eq!(p.state, State::Listening);
        assert_eq!(p.ledger.heard(Sink::Client, None), 3);
        assert_eq!(timer(&a, Timer::PlaybackTimeout), Some(None));
    }

    /// A sentence fully synthesised but still playing on the phone (no
    /// `PlayedSeq` yet) must not shield the agent from a real interruption:
    /// words that are not the sentence still cut it.
    #[test]
    fn client_sink_real_interruption_during_playback_still_cuts_the_agent() {
        let (mut p, t0) = policy(Sink::Client);
        let ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        for seq in 0..10 {
            p.step(
                Input::Packet {
                    speech: ids[0],
                    seq,
                },
                ms(t0, 1310 + u64::from(seq) * 10),
            );
        }
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 1500),
        );
        // Still playing on the client: no `PlayedSeq` yet.
        assert_eq!(p.state, State::Speaking);

        // Stage 1: the gate stays open past `barge_in_min_ms`.
        let a = p.step(Input::Onset, ms(t0, 1700));
        assert_eq!(
            timer(&a, Timer::Hold),
            Some(Some(Duration::from_millis(400)))
        );
        let a = p.step(Input::Timer(Timer::Hold), ms(t0, 2100));
        assert!(
            !a.contains(&Action::Pause),
            "client sink never pauses: {a:?}"
        );
        assert!(a.contains(&Action::State(State::Holding)), "{a:?}");
        // Stage 2: different words from the sentence are a real cut-in.
        let a = p.step(
            Input::Text {
                utterance: 1,
                text: "wait, stop".into(),
                is_final: false,
            },
            ms(t0, 2200),
        );
        assert!(a.contains(&Action::Commit), "{a:?}");
        let a = p.commit(None);
        // 900 ms elapsed since SpeechStarted (1300 -> 2200) across 10 packets (800 ms):
        // the elapsed-time estimate clamps to all 10 published packets, so the full
        // sentence is kept in history rather than erased.
        assert_eq!(
            a,
            vec![
                Action::Timer(Timer::PlaybackTimeout, None),
                Action::StopSpeech,
                Action::Trim {
                    turn: 7,
                    keep: "Let me check the release build quickly.".into()
                },
                Action::Interrupted {
                    heard: 1,
                    dropped: 0,
                    text: Some("wait, stop".into()),
                },
                Action::State(State::Listening),
                Action::VadThreshold(voice::vad::Gate::THRESHOLD),
                Action::Timer(Timer::EndOfTurn, Some(Duration::from_millis(700))),
            ]
        );
        assert_eq!(p.ledger.sentences[0].status, Status::Dropped);
        assert_eq!(p.state, State::Listening);
        // The final finishes the cut-in and is submitted with the interrupted marker.
        p.step(Input::Close, ms(t0, 2600));
        final_text(&mut p, 1, "wait, stop, that's wrong", ms(t0, 2700));
        let a = p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 3400));
        match a.first() {
            Some(Action::Submit { text, interrupted }) => {
                assert!(*interrupted, "{a:?}");
                assert!(
                    text.starts_with("[spoken, ")
                        && text.ends_with(", interrupted] wait, stop, that's wrong"),
                    "{text}"
                );
            }
            other => panic!("expected an interrupted Submit, got {other:?} in {a:?}"),
        }
        assert_eq!(p.state, State::Thinking);
    }

    /// Inside the echo tail after the client confirmed the last packet, words
    /// that do not match the sentence are the user, not echo: submitted.
    #[test]
    fn client_sink_real_words_inside_the_echo_tail_are_submitted() {
        let (mut p, t0) = policy(Sink::Client);
        let ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        for seq in 0..10 {
            p.step(
                Input::Packet {
                    speech: ids[0],
                    seq,
                },
                ms(t0, 1310 + u64::from(seq) * 10),
            );
        }
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 1500),
        );
        p.step(
            Input::PlayedSeq {
                seq: 9,
                speech: Some(ids[0]),
            },
            ms(t0, 2300),
        );
        assert_eq!(p.state, State::Listening);
        // 600 ms after playback ended: well inside ECHO_TAIL.
        let mut acts = Vec::new();
        acts.extend(p.step(Input::Onset, ms(t0, 2500)));
        acts.extend(p.step(Input::Close, ms(t0, 2800)));
        acts.extend(final_text(
            &mut p,
            1,
            "wait, stop, that's wrong",
            ms(t0, 2900),
        ));
        assert!(
            ms(t0, 2900).duration_since(ms(t0, 2300)) < ECHO_TAIL,
            "the words must arrive inside the echo tail"
        );
        acts.extend(p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 3600)));
        assert!(
            acts.iter().any(|x| matches!(
                x,
                Action::Submit { text, .. } if text.ends_with("] wait, stop, that's wrong")
            )),
            "real words inside the echo tail must be submitted, not dropped: {acts:?}"
        );
        assert_eq!(p.state, State::Thinking);
    }

    #[test]
    fn barge_in_final_before_close_is_not_lost() {
        for sink in [Sink::Device, Sink::Client] {
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            p.step(Input::Onset, ms(t0, 1700));
            p.step(Input::Timer(Timer::Hold), ms(t0, 2100));
            assert_eq!(p.state, State::Holding);
            // STT final arrives BEFORE the VAD gate closes.
            let a = final_text(&mut p, 1, "stop, wrong one", ms(t0, 2200));
            assert!(a.contains(&Action::Commit), "{sink:?}: {a:?}");
            let commit_actions = p.commit(None);
            p.step(Input::Close, ms(t0, 2300));
            let a = p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 3000));
            assert!(
                a.iter().any(|x| matches!(
                    x,
                    Action::Submit { text, interrupted: true }
                        if text.ends_with(", interrupted] stop, wrong one")
                )),
                "{sink:?}: cut-in final before Close must submit as interrupted: {a:?}"
            );
            assert!(
                timer(&commit_actions, Timer::EndOfTurn).is_some(),
                "{sink:?}: commit must arm EndOfTurn when cut-in is already final: {commit_actions:?}"
            );
        }
    }

    #[test]
    fn client_sink_cut_keeps_reported_played_packets() {
        let (mut p, t0) = policy(Sink::Client);
        let sentence = "One two three four five six seven eight nine ten.";
        let ids = speaking(&mut p, t0, &[sentence]);
        for seq in 0..10 {
            p.step(
                Input::Packet {
                    speech: ids[0],
                    seq,
                },
                ms(t0, 1310 + u64::from(seq) * 10),
            );
        }
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 1500),
        );
        // Client reports packets 0..=5 (6 of 10) played.
        p.step(
            Input::PlayedSeq {
                seq: 5,
                speech: Some(ids[0]),
            },
            ms(t0, 1800),
        );
        p.step(Input::Onset, ms(t0, 1850));
        p.step(Input::Timer(Timer::Hold), ms(t0, 2250));
        let a = p.step(
            Input::Text {
                utterance: 1,
                text: "wait, stop".into(),
                is_final: false,
            },
            ms(t0, 2300),
        );
        assert!(a.contains(&Action::Commit), "{a:?}");
        let a = p.commit(None);
        let kept = a
            .iter()
            .find_map(|x| match x {
                Action::Trim { keep, .. } => Some(keep.as_str()),
                _ => None,
            })
            .expect("expected Trim action");
        assert_eq!(kept, "One two three four five six");
        let heard = a
            .iter()
            .find_map(|x| match x {
                Action::Interrupted { heard, .. } => Some(*heard),
                _ => None,
            })
            .expect("expected Interrupted action");
        assert!(
            heard > 0,
            "expected Interrupted.heard > 0, got {heard}: {a:?}"
        );
    }

    #[test]
    fn client_sink_cut_without_played_report_estimates_from_elapsed_time() {
        let (mut p, t0) = policy(Sink::Client);
        let sentence = "One two three four five six seven eight nine ten.";
        let ids = speaking(&mut p, t0, &[sentence]);
        // SpeechStarted happened at ms(t0, 1300). 10 packets = 800 ms audio.
        for seq in 0..10 {
            p.step(
                Input::Packet {
                    speech: ids[0],
                    seq,
                },
                ms(t0, 1310 + u64::from(seq) * 10),
            );
        }
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 1450),
        );
        // No PlayedSeq arrives; user cuts in 480 ms after the first packet (6 of 10 packets).
        p.step(Input::Onset, ms(t0, 1350));
        p.step(Input::Timer(Timer::Hold), ms(t0, 1750));
        let a = p.step(
            Input::Text {
                utterance: 1,
                text: "wait, stop".into(),
                is_final: false,
            },
            ms(t0, 1790),
        );
        assert!(a.contains(&Action::Commit), "{a:?}");
        let a = p.commit(None);
        let kept = a
            .iter()
            .find_map(|x| match x {
                Action::Trim { keep, .. } => Some(keep.as_str()),
                _ => None,
            })
            .expect("expected Trim action");
        assert_eq!(kept, "One two three four five six");
        let heard = a
            .iter()
            .find_map(|x| match x {
                Action::Interrupted { heard, .. } => Some(*heard),
                _ => None,
            })
            .expect("expected Interrupted action");
        assert!(
            heard > 0,
            "expected Interrupted.heard > 0, got {heard}: {a:?}"
        );
    }

    #[test]
    fn client_sink_heard_prefix_word_boundaries_and_multi_sentence() {
        // Word-boundary and UTF-8 safety (never slices mid-char or mid-word).
        assert_eq!(heard_prefix("café résumé naïve über", 1, 2), "café résumé");
        assert_eq!(heard_prefix("café résumé naïve über", 0, 4), "");
        assert_eq!(
            heard_prefix("café résumé naïve über", 10, 4),
            "café résumé naïve über"
        );
        assert_eq!(heard_prefix("こんにちは世界", 1, 10), "こんにちは世界");

        // Multi-sentence: sentence 0 confirmed played, sentence 1 partially played, sentence 2 queued.
        let (mut p, t0) = policy(Sink::Client);
        let ids = speaking(
            &mut p,
            t0,
            &[
                "First sentence complete.",
                "One two three four five six seven eight nine ten.",
                "Third never heard.",
            ],
        );
        for seq in 0..4 {
            p.step(
                Input::Packet {
                    speech: ids[0],
                    seq,
                },
                ms(t0, 1310 + u64::from(seq) * 10),
            );
        }
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 1400),
        );
        p.step(
            Input::PlayedSeq {
                seq: 3,
                speech: Some(ids[0]),
            },
            ms(t0, 1650),
        );
        p.step(Input::SpeechStarted(ids[1]), ms(t0, 1700));
        for seq in 0..10 {
            p.step(
                Input::Packet {
                    speech: ids[1],
                    seq,
                },
                ms(t0, 1710 + u64::from(seq) * 10),
            );
        }
        p.step(
            Input::SpeechFinished {
                speech: ids[1],
                done: true,
            },
            ms(t0, 1850),
        );
        p.step(
            Input::PlayedSeq {
                seq: 4,
                speech: Some(ids[1]),
            },
            ms(t0, 2110),
        );
        let a = p.commit(None);
        assert!(
            a.contains(&Action::Trim {
                turn: 7,
                keep: "First sentence complete. One two three four five".into(),
            }),
            "{a:?}"
        );
        assert!(
            a.contains(&Action::Interrupted {
                heard: 2,
                dropped: 1,
                text: None,
            }),
            "{a:?}"
        );

        // Zero elapsed time and no PlayedSeq keeps nothing (heard == 0).
        let (mut p, t0) = policy(Sink::Client);
        let ids = speaking(&mut p, t0, &["One two three four."]);
        p.step(
            Input::Packet {
                speech: ids[0],
                seq: 0,
            },
            ms(t0, 1300),
        );
        let a = p.commit(None);
        assert!(
            a.contains(&Action::Trim {
                turn: 7,
                keep: String::new(),
            }),
            "{a:?}"
        );
        assert!(
            a.contains(&Action::Interrupted {
                heard: 0,
                dropped: 1,
                text: None,
            }),
            "{a:?}"
        );
    }

    /// Host-like test driver: tracks armed timers from `Action::Timer`, fires
    /// due timers in chronological order before each input, and executes
    /// `Policy::commit(None)` immediately on `Action::Commit`.
    struct Host {
        policy: Policy,
        timers: [Option<Instant>; 4],
        log: Vec<(Instant, Action)>,
    }

    impl Host {
        fn new(policy: Policy) -> Self {
            Self {
                policy,
                timers: [None; 4],
                log: Vec::new(),
            }
        }

        fn slot(t: Timer) -> usize {
            match t {
                Timer::EndOfTurn => 0,
                Timer::Hold => 1,
                Timer::Decide => 2,
                Timer::PlaybackTimeout => 3,
            }
        }

        fn timer_for(slot: usize) -> Timer {
            match slot {
                0 => Timer::EndOfTurn,
                1 => Timer::Hold,
                2 => Timer::Decide,
                3 => Timer::PlaybackTimeout,
                _ => unreachable!(),
            }
        }

        fn process(&mut self, at: Instant, actions: Vec<Action>) {
            let mut queue: std::collections::VecDeque<Action> = actions.into();
            while let Some(a) = queue.pop_front() {
                match a {
                    Action::Timer(t, Some(after)) => {
                        self.timers[Self::slot(t)] = Some(at + after);
                    }
                    Action::Timer(t, None) => {
                        self.timers[Self::slot(t)] = None;
                    }
                    Action::Commit => {
                        self.log.push((at, a));
                        for cut in self.policy.commit(None).into_iter().rev() {
                            queue.push_front(cut);
                        }
                        continue;
                    }
                    _ => {}
                }
                self.log.push((at, a));
            }
        }

        fn advance_to(&mut self, until: Instant) {
            while let Some((slot, due)) = self
                .timers
                .iter()
                .enumerate()
                .filter_map(|(i, d)| d.filter(|&due| due <= until).map(|due| (i, due)))
                .min_by_key(|&(_, due)| due)
            {
                self.timers[slot] = None;
                let acts = self.policy.step(Input::Timer(Self::timer_for(slot)), due);
                self.process(due, acts);
            }
        }

        fn step(&mut self, input: Input, at: Instant) {
            self.advance_to(at);
            let acts = self.policy.step(input, at);
            self.process(at, acts);
        }

        fn submits(&self) -> Vec<(Instant, String, bool)> {
            self.log
                .iter()
                .filter_map(|(at, a)| match a {
                    Action::Submit { text, interrupted } => Some((*at, text.clone(), *interrupted)),
                    _ => None,
                })
                .collect()
        }
    }

    #[test]
    fn early_final_with_gate_open_waits_for_close_and_keeps_later_words() {
        for sink in [Sink::Device, Sink::Client] {
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            // Hold fires at 2100 via Host; early final arrives at 2200 while gate stays open.
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "stop".into(),
                    is_final: true,
                },
                ms(t0, 2200),
            );
            // User keeps talking while the gate is still open.
            host.step(
                Input::Text {
                    utterance: 2,
                    text: "go back".into(),
                    is_final: false,
                },
                ms(t0, 2600),
            );
            host.step(
                Input::Text {
                    utterance: 2,
                    text: "go back to the".into(),
                    is_final: false,
                },
                ms(t0, 3000),
            );
            host.step(
                Input::Text {
                    utterance: 2,
                    text: "go back to the first one".into(),
                    is_final: true,
                },
                ms(t0, 3500),
            );
            host.step(Input::Close, ms(t0, 3600));
            assert!(
                host.submits().is_empty(),
                "{sink:?}: must not submit before Close, got: {:?}",
                host.submits()
            );
            host.advance_to(ms(t0, 5000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: expected one submit after Close, got: {submits:?}"
            );
            assert!(
                submits[0].0 > ms(t0, 3600),
                "{sink:?}: submit must happen after Close: {submits:?}"
            );
            assert_eq!(
                submits[0].1, "[spoken, 2 s, interrupted] stop go back to the first one",
                "{sink:?}: unexpected submit text"
            );
            assert!(submits[0].2, "{sink:?}: expected interrupted: true");
        }
    }

    #[test]
    fn closed_partial_is_submitted_when_final_never_arrives() {
        for sink in [Sink::Device, Sink::Client] {
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            // Hold fires at 2100, gate closes at 2150, only a partial arrives at 2200.
            host.step(Input::Close, ms(t0, 2150));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            host.advance_to(ms(t0, 3000));
            host.advance_to(ms(t0, 10_000));
            host.advance_to(ms(t0, 30_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: closed partial must submit when final never arrives, got: {submits:?}"
            );
            assert_eq!(
                submits[0].1, "[spoken, 1 s, interrupted] wait stop",
                "{sink:?}: unexpected submit text"
            );
            assert!(submits[0].2, "{sink:?}: expected interrupted: true");
        }
    }

    #[test]
    fn closed_partial_is_submitted_when_final_is_empty() {
        for sink in [Sink::Device, Sink::Client] {
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(Input::Close, ms(t0, 2150));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            // STT final arrives empty.
            host.step(
                Input::Text {
                    utterance: 1,
                    text: String::new(),
                    is_final: true,
                },
                ms(t0, 2300),
            );
            host.advance_to(ms(t0, 10_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: closed partial must submit when final is empty, got: {submits:?}"
            );
            assert_eq!(
                submits[0].1, "[spoken, 1 s, interrupted] wait stop",
                "{sink:?}: unexpected submit text"
            );
            assert!(submits[0].2, "{sink:?}: expected interrupted: true");
        }
    }

    #[test]
    fn closed_partial_then_final_submits_once_with_the_final() {
        for sink in [Sink::Device, Sink::Client] {
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(Input::Close, ms(t0, 2150));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            // Later final for the same utterance replaces the fallback rather than duplicating it.
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait, stop the build".into(),
                    is_final: true,
                },
                ms(t0, 2300),
            );
            host.advance_to(ms(t0, 10_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: expected one submit, got: {submits:?}"
            );
            assert_eq!(
                submits[0].1, "[spoken, 1 s, interrupted] wait, stop the build",
                "{sink:?}: final must replace closed partial without duplication"
            );
            assert!(submits[0].2, "{sink:?}: expected interrupted: true");
        }
    }

    #[test]
    fn client_sink_queued_sentence_keeps_only_what_could_have_played() {
        let (mut p, t0) = policy(Sink::Client);
        let a_text = "Alpha release build looks clean.";
        let b_text = "One two three four five six seven eight nine ten.";
        let ids = speaking(&mut p, t0, &[a_text, b_text]);
        // A's 10 packets go out at 1300..1400 (800 ms of audio).
        for seq in 0..10 {
            p.step(
                Input::Packet {
                    speech: ids[0],
                    seq,
                },
                ms(t0, 1300 + u64::from(seq) * 10),
            );
        }
        p.step(
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
            ms(t0, 1400),
        );
        // B's SpeechStarted arrives at 1420 while A is still playing on the client.
        p.step(Input::SpeechStarted(ids[1]), ms(t0, 1420));
        for seq in 0..10 {
            p.step(
                Input::Packet {
                    speech: ids[1],
                    seq,
                },
                ms(t0, 1430 + u64::from(seq) * 10),
            );
        }
        p.step(
            Input::SpeechFinished {
                speech: ids[1],
                done: true,
            },
            ms(t0, 1520),
        );
        // A is confirmed played (seq 9) at 2100.
        p.step(
            Input::PlayedSeq {
                seq: 9,
                speech: Some(ids[0]),
            },
            ms(t0, 2100),
        );
        // Cut comes at 2600: only 500 ms (~6 of 10 packets) of B could have played.
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 2150));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait, stop".into(),
                is_final: false,
            },
            ms(t0, 2600),
        );
        let kept = host
            .log
            .iter()
            .find_map(|(_, a)| match a {
                Action::Trim { keep, .. } => Some(keep.as_str()),
                _ => None,
            })
            .expect("expected Trim action");
        assert_eq!(
            kept, "Alpha release build looks clean. One two three four five six",
            "B playback starts no earlier than A's end (2100), so at 2600 only ~6 of 10 packets played"
        );
        let (heard, dropped) = host
            .log
            .iter()
            .find_map(|(_, a)| match a {
                Action::Interrupted { heard, dropped, .. } => Some((*heard, *dropped)),
                _ => None,
            })
            .expect("expected Interrupted action");
        assert_eq!((heard, dropped), (2, 0));
    }

    #[test]
    fn client_sink_repeated_legacy_report_does_not_credit_next_sentence() {
        // Test both when B is still Playing and when B already finished synthesizing (Played).
        for b_finished in [false, true] {
            let (mut p, t0) = policy(Sink::Client);
            let a_text = "Alpha release build looks clean.";
            let b_text = "One two three four five six seven eight nine ten.";
            let ids = speaking(&mut p, t0, &[a_text, b_text]);
            for seq in 0..10 {
                p.step(
                    Input::Packet {
                        speech: ids[0],
                        seq,
                    },
                    ms(t0, 1300 + u64::from(seq) * 10),
                );
            }
            p.step(
                Input::SpeechFinished {
                    speech: ids[0],
                    done: true,
                },
                ms(t0, 1400),
            );
            p.step(Input::SpeechStarted(ids[1]), ms(t0, 1420));
            for seq in 0..10 {
                p.step(
                    Input::Packet {
                        speech: ids[1],
                        seq,
                    },
                    ms(t0, 1430 + u64::from(seq) * 10),
                );
            }
            if b_finished {
                p.step(
                    Input::SpeechFinished {
                        speech: ids[1],
                        done: true,
                    },
                    ms(t0, 1520),
                );
            }
            // A finishes at 2100 via legacy report.
            p.step(
                Input::PlayedSeq {
                    seq: 9,
                    speech: None,
                },
                ms(t0, 2100),
            );
            // A repeated legacy report (seq 9, speech: None) arrives at 2100 (0 ms into B).
            p.step(
                Input::PlayedSeq {
                    seq: 9,
                    speech: None,
                },
                ms(t0, 2100),
            );
            // Cut comes at 2100 (0 ms into B).
            let a = p.commit(None);
            let kept = a
                .iter()
                .find_map(|x| match x {
                    Action::Trim { keep, .. } => Some(keep.as_str()),
                    _ => None,
                })
                .expect("expected Trim action");
            assert_eq!(
                kept, a_text,
                "b_finished={b_finished}: ambiguous legacy report at 0 ms into B must keep only Alpha"
            );
            let (heard, dropped) = a
                .iter()
                .find_map(|x| match x {
                    Action::Interrupted { heard, dropped, .. } => Some((*heard, *dropped)),
                    _ => None,
                })
                .expect("expected Interrupted action");
            assert_eq!(
                (heard, dropped),
                (1, 1),
                "b_finished={b_finished}: only Alpha should count as heard"
            );
        }
    }

    #[test]
    fn early_punctuated_final_with_gate_open_rearms_eot_until_close() {
        for sink in [Sink::Device, Sink::Client] {
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            // Punctuated early final at 2200 while the gate is still open arms EOT for 250 ms
            // (2450). With no partial before 2600, EOT fires at 2450 and must re-arm rather than
            // submitting "Stop." alone.
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "Stop.".into(),
                    is_final: true,
                },
                ms(t0, 2200),
            );
            host.step(
                Input::Text {
                    utterance: 2,
                    text: "go back".into(),
                    is_final: false,
                },
                ms(t0, 2600),
            );
            host.step(
                Input::Text {
                    utterance: 2,
                    text: "go back to the first one".into(),
                    is_final: true,
                },
                ms(t0, 3000),
            );
            host.step(Input::Close, ms(t0, 3100));
            assert!(
                host.submits().is_empty(),
                "{sink:?}: must not submit before Close, got: {:?}",
                host.submits()
            );
            host.advance_to(ms(t0, 10_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: expected one submit after Close, got: {submits:?}"
            );
            assert_eq!(
                submits[0].0,
                ms(t0, 3800),
                "{sink:?}: expected submit at 3800 (Close + 700 ms): {submits:?}"
            );
            assert_eq!(
                submits[0].1, "[spoken, 2 s, interrupted] Stop. go back to the first one",
                "{sink:?}: unexpected submit text"
            );
            assert!(submits[0].2, "{sink:?}: expected interrupted: true");
        }
    }

    #[test]
    fn client_sink_legacy_repeat_before_next_sentence_reports_does_not_overcredit() {
        let (mut p, t0) = policy(Sink::Client);
        let a_text = "Alpha one two three four five six seven eight nine.";
        let b_text = "Bravo one two three four five six seven eight nine.";
        let ids = speaking(&mut p, t0, &[a_text, b_text]);
        let mut host = Host::new(p);
        let mut events: Vec<(u64, Input)> = (0..10)
            .map(|seq| {
                (
                    1300 + u64::from(seq) * 10,
                    Input::Packet {
                        speech: ids[0],
                        seq,
                    },
                )
            })
            .collect();
        events.push((
            1400,
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
        ));
        events.push((1420, Input::SpeechStarted(ids[1])));
        events.extend((0..10).map(|seq| {
            (
                1421 + u64::from(seq) * 10,
                Input::Packet {
                    speech: ids[1],
                    seq,
                },
            )
        }));
        events.push((
            1521,
            Input::SpeechFinished {
                speech: ids[1],
                done: true,
            },
        ));
        // Legacy completion for A at 2100, repeated seq 9 at 2150, then B's seq 0/1/2.
        events.push((2000, Input::Onset));
        events.push((
            2100,
            Input::PlayedSeq {
                seq: 9,
                speech: None,
            },
        ));
        events.push((
            2150,
            Input::PlayedSeq {
                seq: 9,
                speech: None,
            },
        ));
        events.push((
            2180,
            Input::PlayedSeq {
                seq: 0,
                speech: None,
            },
        ));
        events.push((
            2260,
            Input::PlayedSeq {
                seq: 1,
                speech: None,
            },
        ));
        events.push((
            2300,
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
        ));
        events.push((
            2340,
            Input::PlayedSeq {
                seq: 2,
                speech: None,
            },
        ));
        events.sort_by_key(|(at, _)| *at);
        for (at, input) in events {
            host.step(input, ms(t0, at));
        }
        // Cut at 2400 (300 ms into B): B must keep 3 packets' words, not be marked fully played.
        host.advance_to(ms(t0, 2400));
        assert!(
            !host.policy.ledger.sentences[1].remote_played,
            "repeated legacy seq must not cause B's seq 0 to mark B fully played"
        );
        let kept = host
            .log
            .iter()
            .find_map(|(_, a)| match a {
                Action::Trim { keep, .. } => Some(keep.as_str()),
                _ => None,
            })
            .expect("expected Trim action on cut at 2400");
        assert_eq!(
            kept, "Alpha one two three four five six seven eight nine. Bravo one two",
            "B must keep 3 packets (Bravo one two) at 2400"
        );
        let (heard, dropped) = host
            .log
            .iter()
            .find_map(|(_, a)| match a {
                Action::Interrupted { heard, dropped, .. } => Some((*heard, *dropped)),
                _ => None,
            })
            .expect("expected Interrupted action on cut at 2400");
        assert_eq!((heard, dropped), (2, 0));
    }

    #[test]
    fn client_sink_report_lag_does_not_undercredit_next_sentence() {
        for lag_ms in [0u64, 100, 150, 250] {
            let (mut p, t0) = policy(Sink::Client);
            let a_text = "Alpha one two three four five six seven eight nine.";
            let b_text = "Bravo one two three four five six seven eight nine.";
            let ids = speaking(&mut p, t0, &[a_text, b_text]);
            let mut host = Host::new(p);
            let mut events: Vec<(u64, Input)> = (0..10)
                .map(|seq| {
                    (
                        1300 + u64::from(seq) * 10,
                        Input::Packet {
                            speech: ids[0],
                            seq,
                        },
                    )
                })
                .collect();
            events.push((
                1400,
                Input::SpeechFinished {
                    speech: ids[0],
                    done: true,
                },
            ));
            events.push((1420, Input::SpeechStarted(ids[1])));
            events.extend((0..10).map(|seq| {
                (
                    1421 + u64::from(seq) * 10,
                    Input::Packet {
                        speech: ids[1],
                        seq,
                    },
                )
            }));
            events.push((
                1521,
                Input::SpeechFinished {
                    speech: ids[1],
                    done: true,
                },
            ));
            // A finishes real playback at 2100 (1300 + 10 * 80 ms), but its completion report
            // arrives `lag_ms` late. B's seq 3 report arrives on time at 2420 (2100 + 4 * 80 ms),
            // and the cut lands 10 ms later at 2430 (Onset 2030 + 400 ms hold).
            events.push((2030, Input::Onset));
            events.push((
                2100 + lag_ms,
                Input::PlayedSeq {
                    seq: 9,
                    speech: Some(ids[0]),
                },
            ));
            events.push((
                2300,
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
            ));
            events.push((
                2420,
                Input::PlayedSeq {
                    seq: 3,
                    speech: Some(ids[1]),
                },
            ));
            events.sort_by_key(|(at, _)| *at);
            for (at, input) in events {
                host.step(input, ms(t0, at));
            }
            host.advance_to(ms(t0, 2430));
            let kept = host
                .log
                .iter()
                .find_map(|(_, a)| match a {
                    Action::Trim { keep, .. } => Some(keep.as_str()),
                    _ => None,
                })
                .expect("expected Trim action");
            assert_eq!(
                kept, "Alpha one two three four five six seven eight nine. Bravo one two three",
                "lag_ms={lag_ms}: A's report lag must not clamp B's 4 genuinely played packets"
            );
            let (heard, dropped) = host
                .log
                .iter()
                .find_map(|(_, a)| match a {
                    Action::Interrupted { heard, dropped, .. } => Some((*heard, *dropped)),
                    _ => None,
                })
                .expect("expected Interrupted action");
            assert_eq!((heard, dropped), (2, 0), "lag_ms={lag_ms}");
        }
    }

    #[test]
    fn closed_partial_late_final_within_grace_is_submitted_once() {
        for sink in [Sink::Device, Sink::Client] {
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(Input::Close, ms(t0, 2150));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            // EOT fires at 2900; late final arrives at 3000 (within grace).
            host.advance_to(ms(t0, 2999));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait, stop the build".into(),
                    is_final: true,
                },
                ms(t0, 3000),
            );
            host.advance_to(ms(t0, 10_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: expected one submit, got: {submits:?}"
            );
            assert_eq!(
                submits[0].0,
                ms(t0, 3000),
                "{sink:?}: late final arriving during grace must submit immediately at 3000, got: {submits:?}"
            );
            assert_eq!(
                submits[0].1, "[spoken, 1 s, interrupted] wait, stop the build",
                "{sink:?}: late final within grace must not lose words"
            );
            assert!(submits[0].2, "{sink:?}: expected interrupted: true");
        }
    }

    #[test]
    fn closed_partial_late_final_after_grace_falls_back_once_and_ignores_final() {
        for sink in [Sink::Device, Sink::Client] {
            // (1) Late final arrives while still in Thinking after grace expires.
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(Input::Close, ms(t0, 2150));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            host.advance_to(ms(t0, 4899));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait, stop the build".into(),
                    is_final: true,
                },
                ms(t0, 4900),
            );
            host.advance_to(ms(t0, 10_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: late final after grace must never cause a second Submit: {submits:?}"
            );
            assert_eq!(
                submits[0].0,
                ms(t0, 2900) + LATE_FINAL_GRACE,
                "{sink:?}: fallback must submit at 2900 + grace: {submits:?}"
            );
            assert_eq!(
                submits[0].1, "[spoken, 1 s, interrupted] wait stop",
                "{sink:?}: unexpected fallback text"
            );
            assert!(submits[0].2, "{sink:?}: expected interrupted: true");

            // (2) Even if the next turn finishes quickly and returns to Listening before
            // the stale final arrives at 4900, it must still never cause a second Submit.
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(Input::Close, ms(t0, 2150));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            host.advance_to(ms(t0, 4400));
            host.step(Input::TurnStarted(8), ms(t0, 4500));
            host.step(Input::TurnFinished("end_turn".into()), ms(t0, 4600));
            assert_eq!(host.policy.state, State::Listening);
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait, stop the build".into(),
                    is_final: true,
                },
                ms(t0, 4900),
            );
            host.advance_to(ms(t0, 10_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: stale final arriving in Listening must never cause a second Submit: {submits:?}"
            );
        }
    }

    #[test]
    fn open_gate_final_without_close_submits_at_cap() {
        for sink in [Sink::Device, Sink::Client] {
            // (1) Early final at commit (N1): submits at onset + OPEN_GATE_CAP.
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "stop".into(),
                    is_final: true,
                },
                ms(t0, 2200),
            );
            host.advance_to(ms(t0, 40_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: open-gate hold without Close must submit at cap: {submits:?}"
            );
            assert_eq!(
                submits[0].0,
                ms(t0, 1700) + OPEN_GATE_CAP,
                "{sink:?}: submit must land at onset + cap: {submits:?}"
            );
            assert_eq!(
                submits[0].1, "[spoken, 1 s, interrupted] stop",
                "{sink:?}: unexpected submit text"
            );
            assert!(submits[0].2, "{sink:?}: expected interrupted: true");

            // (2) Final arrives well after onset while gate stays open: the cap is
            // measured from onset (1700), not from the final (6000).
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: true,
                },
                ms(t0, 6000),
            );
            host.advance_to(ms(t0, 40_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: delayed final without Close must submit once at onset + cap: {submits:?}"
            );
            assert_eq!(
                submits[0].0,
                ms(t0, 1700) + OPEN_GATE_CAP,
                "{sink:?}: cap must be measured from onset (1700), not final (6000): {submits:?}"
            );
            assert!(
                submits[0].1.ends_with(", interrupted] wait stop"),
                "{sink:?}: unexpected submit text: {:?}",
                submits[0].1
            );
            assert!(submits[0].2, "{sink:?}: expected interrupted: true");
        }
    }

    #[test]
    fn open_gate_final_with_close_before_cap_submits_after_close() {
        for sink in [Sink::Device, Sink::Client] {
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "stop".into(),
                    is_final: true,
                },
                ms(t0, 2200),
            );
            host.step(Input::Close, ms(t0, 8000));
            host.advance_to(ms(t0, 30_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{sink:?}: Close before cap must submit once: {submits:?}"
            );
            assert_eq!(
                submits[0].0,
                ms(t0, 8700),
                "{sink:?}: submit must land at Close + end_of_turn_ms: {submits:?}"
            );
            assert_eq!(
                submits[0].1, "[spoken, 7 s, interrupted] stop",
                "{sink:?}: unexpected submit text"
            );
            assert!(submits[0].2, "{sink:?}: expected interrupted: true");
        }
    }

    #[test]
    fn client_sink_queued_sentence_gets_no_credit_before_first_packet() {
        let a_text = "Alpha one two three four five six seven eight nine.";
        let b_text = "Bravo one two three four five six seven eight nine.";

        // N15a: A has 4 packets (est end 1620, reported at 1620). B's SpeechStarted arrives at
        // 1420, first packet at 3120 (1500 ms TTS lag after A's end), cut at 3320 (200 ms into B).
        let (mut p, t0) = policy(Sink::Client);
        let ids = speaking(&mut p, t0, &[a_text, b_text]);
        let mut host = Host::new(p);
        let mut events: Vec<(u64, Input)> = (0..4)
            .map(|seq| {
                (
                    1300 + u64::from(seq) * 10,
                    Input::Packet {
                        speech: ids[0],
                        seq,
                    },
                )
            })
            .collect();
        events.push((
            1340,
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
        ));
        events.push((1420, Input::SpeechStarted(ids[1])));
        events.push((
            1620,
            Input::PlayedSeq {
                seq: 3,
                speech: Some(ids[0]),
            },
        ));
        events.extend((0..10).map(|seq| {
            (
                3120 + u64::from(seq) * 10,
                Input::Packet {
                    speech: ids[1],
                    seq,
                },
            )
        }));
        events.push((
            3220,
            Input::SpeechFinished {
                speech: ids[1],
                done: true,
            },
        ));
        events.push((2920, Input::Onset));
        events.push((
            3000,
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
        ));
        events.sort_by_key(|(at, _)| *at);
        for (at, input) in events {
            host.step(input, ms(t0, at));
        }
        host.advance_to(ms(t0, 3320));
        let kept = host
            .log
            .iter()
            .find_map(|(_, a)| match a {
                Action::Trim { keep, .. } => Some(keep.as_str()),
                _ => None,
            })
            .expect("expected Trim action for N15a");
        let b_kept = kept
            .strip_prefix(a_text)
            .expect("A must be kept in full")
            .trim();
        assert!(
            b_kept.split_whitespace().count() <= 3,
            "N15a: at most 3 packets of B could have played in 200 ms after first packet, kept={kept:?}"
        );
        assert_eq!(kept, format!("{a_text} Bravo one"));

        // N15b: cut at 2620, before B's first packet arrives -> B gets no credit and is dropped.
        let (mut p, t0) = policy(Sink::Client);
        let ids = speaking(&mut p, t0, &[a_text, b_text]);
        let mut host = Host::new(p);
        let mut events: Vec<(u64, Input)> = (0..4)
            .map(|seq| {
                (
                    1300 + u64::from(seq) * 10,
                    Input::Packet {
                        speech: ids[0],
                        seq,
                    },
                )
            })
            .collect();
        events.push((
            1340,
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
        ));
        events.push((1420, Input::SpeechStarted(ids[1])));
        events.push((
            1620,
            Input::PlayedSeq {
                seq: 3,
                speech: Some(ids[0]),
            },
        ));
        events.push((2220, Input::Onset));
        events.push((
            2300,
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
        ));
        events.sort_by_key(|(at, _)| *at);
        for (at, input) in events {
            host.step(input, ms(t0, at));
        }
        host.advance_to(ms(t0, 2620));
        let kept = host
            .log
            .iter()
            .find_map(|(_, a)| match a {
                Action::Trim { keep, .. } => Some(keep.as_str()),
                _ => None,
            })
            .expect("expected Trim action for N15b");
        assert_eq!(kept, a_text);
        let (heard, dropped) = host
            .log
            .iter()
            .find_map(|(_, a)| match a {
                Action::Interrupted { heard, dropped, .. } => Some((*heard, *dropped)),
                _ => None,
            })
            .expect("expected Interrupted action for N15b");
        assert_eq!((heard, dropped), (1, 1));
    }

    #[test]
    fn client_sink_first_sentence_gets_no_credit_before_first_packet() {
        let a_text = "Alpha one two three four five six seven eight nine.";
        // N15c: first sentence SpeechStarted at 1300, first packet at 2800 (1500 ms TTS lag),
        // cut at 3000 (200 ms after first packet), no PlayedSeq reports.
        let (mut p, t0) = policy(Sink::Client);
        let ids = speaking(&mut p, t0, &[a_text]);
        let mut host = Host::new(p);
        let mut events: Vec<(u64, Input)> = (0..10)
            .map(|seq| {
                (
                    2800 + u64::from(seq) * 10,
                    Input::Packet {
                        speech: ids[0],
                        seq,
                    },
                )
            })
            .collect();
        events.push((
            2900,
            Input::SpeechFinished {
                speech: ids[0],
                done: true,
            },
        ));
        events.push((2600, Input::Onset));
        events.push((
            2700,
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
        ));
        events.sort_by_key(|(at, _)| *at);
        for (at, input) in events {
            host.step(input, ms(t0, at));
        }
        host.advance_to(ms(t0, 3000));
        let kept = host
            .log
            .iter()
            .find_map(|(_, a)| match a {
                Action::Trim { keep, .. } => Some(keep.as_str()),
                _ => None,
            })
            .expect("expected Trim action for N15c");
        assert!(
            kept.split_whitespace().count() <= 3,
            "N15c: at most 3 packets of A could have played in 200 ms after first packet, kept={kept:?}"
        );
        assert_eq!(kept, "Alpha one");
    }

    #[test]
    fn speech_resuming_during_grace_keeps_all_words() {
        for sink in [Sink::Device, Sink::Client] {
            for (u1_final_at, expected_body) in [
                (Some(3300u64), "wait, stop the build and the tests"),
                (None, "wait stop and the tests"),
                (Some(6000), "wait stop and the tests"),
            ] {
                for partials in [vec![3600u64], vec![3500, 4300]] {
                    let (mut p, t0) = policy(sink);
                    let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
                    let mut host = Host::new(p);
                    let mut events: Vec<(u64, Input)> = vec![
                        (1700, Input::Onset),
                        (2150, Input::Close),
                        (
                            2200,
                            Input::Text {
                                utterance: 1,
                                text: "wait stop".into(),
                                is_final: false,
                            },
                        ),
                        (3200, Input::Onset),
                        (4400, Input::Close),
                        (
                            4600,
                            Input::Text {
                                utterance: 2,
                                text: "and the tests".into(),
                                is_final: true,
                            },
                        ),
                    ];
                    for &pt in &partials {
                        events.push((
                            pt,
                            Input::Text {
                                utterance: 2,
                                text: "and the tests".into(),
                                is_final: false,
                            },
                        ));
                    }
                    if let Some(ft) = u1_final_at {
                        events.push((
                            ft,
                            Input::Text {
                                utterance: 1,
                                text: "wait, stop the build".into(),
                                is_final: true,
                            },
                        ));
                    }
                    events.sort_by_key(|(at, _)| *at);
                    for (at, input) in events {
                        host.step(input, ms(t0, at));
                    }
                    host.advance_to(ms(t0, 12_000));
                    let submits = host.submits();
                    assert_eq!(
                        submits.len(),
                        1,
                        "{sink:?} u1_final={u1_final_at:?} partials={partials:?}: expected exactly one submit: {submits:?}"
                    );
                    assert_eq!(
                        submits[0].1,
                        format!("[spoken, 3 s, interrupted] {expected_body}"),
                        "{sink:?} u1_final={u1_final_at:?} partials={partials:?}: resumed speech lost words"
                    );
                    assert!(submits[0].2, "{sink:?}: expected interrupted: true");
                }
            }
        }

        // Bounded by cap if speech resumes during grace and Close never arrives.
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(Input::Close, ms(t0, 2150));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
            ms(t0, 2200),
        );
        host.step(Input::Onset, ms(t0, 3200));
        host.step(
            Input::Text {
                utterance: 2,
                text: "and the tests".into(),
                is_final: false,
            },
            ms(t0, 3600),
        );
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "expected bounded submit at cap: {submits:?}"
        );
        assert_eq!(
            submits[0].0,
            ms(t0, 3200) + OPEN_GATE_CAP,
            "resumed open gate without Close must submit at resumed onset + cap: {submits:?}"
        );
        assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] wait stop");
    }

    #[test]
    fn early_final_held_past_vad_max_open_keeps_all_words() {
        for close in [16_712u64, 16_900, 19_692] {
            for lag in [100u64, 200, 600] {
                let (mut p, t0) = policy(Sink::Device);
                let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
                let mut host = Host::new(p);
                let mut events = vec![
                    (1700u64, Input::Onset),
                    (
                        2200,
                        Input::Text {
                            utterance: 1,
                            text: "Stop.".into(),
                            is_final: true,
                        },
                    ),
                ];
                let mut t = 2300u64;
                while t < close {
                    events.push((
                        t,
                        Input::Text {
                            utterance: 2,
                            text: "and keep going with the build".into(),
                            is_final: false,
                        },
                    ));
                    t += 500;
                }
                events.push((close, Input::Close));
                events.push((
                    close + lag,
                    Input::Text {
                        utterance: 2,
                        text: "and keep going with the build please".into(),
                        is_final: true,
                    },
                ));
                events.sort_by_key(|(at, _)| *at);
                for (at, input) in events {
                    host.step(input, ms(t0, at));
                }
                host.advance_to(ms(t0, 35_000));
                let submits = host.submits();
                assert_eq!(
                    submits.len(),
                    1,
                    "close={close} lag={lag}: expected one submit, got: {submits:?}"
                );
                assert!(
                    submits[0]
                        .1
                        .ends_with(", interrupted] Stop. and keep going with the build please"),
                    "close={close} lag={lag}: lost words after early final: {:?}",
                    submits[0].1
                );
                assert!(
                    submits[0].2,
                    "close={close} lag={lag}: expected interrupted"
                );
            }
        }

        let max_open_samples =
            (voice::vad::Gate::MAX_OPEN + voice::vad::Gate::PREROLL) * voice::vad::FRAME;
        assert!(
            OPEN_GATE_FINISH_SLACK >= voice::mlx::deadline_for(max_open_samples),
            "OPEN_GATE_FINISH_SLACK ({OPEN_GATE_FINISH_SLACK:?}) must cover mlx::deadline_for at MAX_OPEN+PREROLL ({:?})",
            voice::mlx::deadline_for(max_open_samples)
        );

        // With no Close and no u2 final (frames stopped), the pending early final still
        // submits at the bounded deadline owned by policy.rs.
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(
            Input::Text {
                utterance: 1,
                text: "Stop.".into(),
                is_final: true,
            },
            ms(t0, 2200),
        );
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "no-Close fallback must submit once: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 1700) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] Stop.");
    }

    #[test]
    fn turn_started_during_grace_submits_fallback_without_stranding() {
        // (1) P8b: TurnStarted during grace, TurnFinished, no more speech at all.
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(Input::Close, ms(t0, 2150));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
            ms(t0, 2200),
        );
        host.advance_to(ms(t0, 3299));
        host.step(Input::TurnStarted(9), ms(t0, 3300));
        host.step(Input::TurnFinished("end_turn".into()), ms(t0, 5000));
        host.advance_to(ms(t0, 30_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "TurnStarted during grace must submit fallback rather than stranding it: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 3300));
        assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] wait stop");
        assert!(submits[0].2);
        assert_eq!(host.policy.state, State::Listening);
        assert!(
            host.policy.pending.is_empty(),
            "fallback must not be stranded in pending: {:?}",
            host.policy.pending
        );

        // (2) A late u1 final after TurnStarted flushed the fallback is discarded, and
        // a subsequent normal turn (G4 TurnStarted) submits cleanly on its own.
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait, stop the build".into(),
                is_final: true,
            },
            ms(t0, 30_500),
        );
        host.step(Input::Onset, ms(t0, 31_000));
        host.step(
            Input::Text {
                utterance: 2,
                text: "next thing".into(),
                is_final: true,
            },
            ms(t0, 31_400),
        );
        host.step(Input::Close, ms(t0, 31_500));
        host.advance_to(ms(t0, 35_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            2,
            "late u1 final must not submit and next turn must submit independently: {submits:?}"
        );
        assert_eq!(submits[1].1, "[spoken, 1 s] next thing");
        assert!(!submits[1].2);
    }

    #[test]
    fn closed_partial_empty_final_during_grace_submits_immediately() {
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(Input::Close, ms(t0, 2150));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
            ms(t0, 2200),
        );
        // EOT fires at 2900 -> Waiting; empty final arrives at 3100 -> submits at 3100.
        host.advance_to(ms(t0, 3099));
        host.step(
            Input::Text {
                utterance: 1,
                text: String::new(),
                is_final: true,
            },
            ms(t0, 3100),
        );
        host.advance_to(ms(t0, 10_000));
        let submits = host.submits();
        assert_eq!(submits.len(), 1, "expected one submit: {submits:?}");
        assert_eq!(
            submits[0].0,
            ms(t0, 3100),
            "empty final during grace must submit immediately at 3100: {submits:?}"
        );
        assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] wait stop");
        assert!(submits[0].2);
    }

    #[test]
    fn cancel_and_error_clear_gate_open_and_fallback_grace() {
        // (1) TurnFinished("cancelled" | "error") clears gate_open_until.
        for reason in ["cancelled", "error"] {
            let (mut p, t0) = policy(Sink::Device);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "stop".into(),
                    is_final: true,
                },
                ms(t0, 2200),
            );
            assert!(host.policy.gate_open_until.is_some());
            host.step(Input::TurnFinished(reason.into()), ms(t0, 2500));
            assert!(
                host.policy.gate_open_until.is_none(),
                "{reason}: must clear gate_open_until"
            );
            host.advance_to(ms(t0, 5_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "{reason}: cleared gate_open_until must let EOT submit at 2900: {submits:?}"
            );
            assert_eq!(submits[0].0, ms(t0, 2900));
        }

        // (2) TurnFinished("cancelled" | "error") clears pending_fallback and FallbackGrace.
        for reason in ["cancelled", "error"] {
            let (mut p, t0) = policy(Sink::Device);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(Input::Close, ms(t0, 2150));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            host.advance_to(ms(t0, 3299));
            assert_eq!(host.policy.fallback_grace, FallbackGrace::Waiting);
            host.step(Input::TurnFinished(reason.into()), ms(t0, 3300));
            assert!(
                host.policy.pending_fallback.is_none(),
                "{reason}: must clear pending_fallback"
            );
            assert_eq!(
                host.policy.fallback_grace,
                FallbackGrace::Pending,
                "{reason}: must reset fallback_grace to Pending"
            );
            // Empty final at 3500 must NOT early-exit now that grace state was cleared.
            host.step(
                Input::Text {
                    utterance: 1,
                    text: String::new(),
                    is_final: true,
                },
                ms(t0, 3500),
            );
            host.advance_to(ms(t0, 5_000));
            let submits = host.submits();
            assert_eq!(submits.len(), 1);
            assert_eq!(
                submits[0].0,
                ms(t0, 3900),
                "{reason}: empty final after grace cleared must not early-submit at 3500: {submits:?}"
            );
        }
    }

    #[test]
    fn turn_started_while_gate_open_preserves_gate_open_until() {
        // TurnStarted in Listening while the gate is open must NOT flush the
        // open-gate partial early or clear gate_open_until; it keeps collecting
        // until Close or cap so mid-utterance words are never dropped.
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
            ms(t0, 2200),
        );
        assert!(host.policy.gate_open_until.is_some());
        host.step(Input::TurnStarted(9), ms(t0, 2500));
        assert!(
            host.policy.gate_open_until.is_some(),
            "TurnStarted while gate is open must keep gate_open_until"
        );
        assert_eq!(host.policy.state, State::Listening);
        assert!(host.submits().is_empty());
        host.step(Input::TurnFinished("end_turn".into()), ms(t0, 3000));
        host.step(Input::Onset, ms(t0, 4000));
        host.step(
            Input::Text {
                utterance: 2,
                text: "next thing".into(),
                is_final: true,
            },
            ms(t0, 4400),
        );
        host.advance_to(ms(t0, 30_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "Open-gate partial kept across TurnStarted submits together at cap: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 1700) + OPEN_GATE_CAP);
        assert_eq!(
            submits[0].1,
            "[spoken, 1 s, interrupted] wait stop next thing"
        );
        assert!(submits[0].2);
    }

    #[test]
    fn onset_during_grace_without_close_submits_at_cap() {
        // E3: Waiting with "wait stop" pending, Onset at 3200, then nothing ->
        // exactly one Submit at 3200 + OPEN_GATE_CAP (28692).
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(Input::Close, ms(t0, 2150));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
            ms(t0, 2200),
        );
        host.advance_to(ms(t0, 3199));
        assert_eq!(host.policy.fallback_grace, FallbackGrace::Waiting);
        host.step(Input::Onset, ms(t0, 3200));
        host.advance_to(ms(t0, 60_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "E3: onset during Waiting with no Close must submit at cap: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 3200) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] wait stop");
        assert!(submits[0].2);
        assert_eq!(host.policy.state, State::Thinking);
        assert!(host.policy.pending.is_empty());

        // E3b: a late u1 final arriving after that cap-forced submit is discarded
        // and must not produce a second Submit.
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait, stop the build".into(),
                is_final: true,
            },
            ms(t0, 61_000),
        );
        host.advance_to(ms(t0, 70_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "E3b: late u1 final after cap-forced fallback submit must not duplicate: {submits:?}"
        );

        // After E3b discards u1's late final, a short new utterance (< barge_in_min_ms)
        // must clear any stale post_cap_open on Onset and not cancel the reply (pins N5b).
        let log_before_short = host.log.len();
        host.step(Input::Onset, ms(t0, 71_000));
        host.step(Input::Close, ms(t0, 71_100));
        host.step(
            Input::Text {
                utterance: 2,
                text: "hello there".into(),
                is_final: true,
            },
            ms(t0, 71_100),
        );
        host.advance_to(ms(t0, 75_000));
        let unexpected: Vec<_> = host.log[log_before_short..]
            .iter()
            .filter(|(_, a)| {
                matches!(
                    a,
                    Action::StopSpeech | Action::Cancel(_) | Action::Submit { .. }
                )
            })
            .collect();
        assert!(
            unexpected.is_empty(),
            "short utterance after E3b must not cancel or submit: {unexpected:?}"
        );
    }

    fn run_e1_post_cap(close: u64, partials_after_cap: bool, send_turn_started: bool) {
        let cap_ms = 1700 + OPEN_GATE_CAP.as_millis() as u64;
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        let mut events: Vec<(u64, Input)> = vec![
            (1700, Input::Onset),
            (
                2200,
                Input::Text {
                    utterance: 1,
                    text: "Stop.".into(),
                    is_final: true,
                },
            ),
        ];
        let partial_limit = if partials_after_cap { close } else { cap_ms };
        let mut t = 2300u64;
        while t < partial_limit {
            events.push((
                t,
                Input::Text {
                    utterance: 2,
                    text: "and keep going with the build".into(),
                    is_final: false,
                },
            ));
            t += 500;
        }
        if send_turn_started {
            events.push((cap_ms + 50, Input::TurnStarted(8)));
        }
        events.push((close, Input::Close));
        events.sort_by_key(|(at, _)| *at);
        for (at, input) in events {
            host.step(input, ms(t0, at));
        }
        assert_eq!(
            host.policy.state,
            State::Thinking,
            "E1 close={close} partials_after_cap={partials_after_cap} turn_started={send_turn_started}: expected Thinking just before post-cap Final"
        );
        let log_before_final = host.log.len();
        host.step(
            Input::Text {
                utterance: 2,
                text: "and keep going with the build please".into(),
                is_final: true,
            },
            ms(t0, close),
        );
        host.advance_to(ms(t0, 60_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            2,
            "E1 close={close} partials_after_cap={partials_after_cap} turn_started={send_turn_started}: expected two submits (cap + rest), got: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, cap_ms));
        assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] Stop.");
        assert!(submits[0].2);
        let after_final = &host.log[log_before_final..];
        let stop_idx = after_final
            .iter()
            .position(|(at, a)| *at == ms(t0, close) && matches!(a, Action::StopSpeech))
            .unwrap_or_else(|| {
                panic!("E1 close={close}: expected StopSpeech at post-cap Final in Thinking, got: {after_final:?}")
            });
        let cancel_idx = after_final
            .iter()
            .position(|(at, a)| *at == ms(t0, close) && matches!(a, Action::Cancel(None)))
            .unwrap_or_else(|| {
                panic!("E1 close={close}: expected Cancel(None) at post-cap Final in Thinking, got: {after_final:?}")
            });
        let submit_idx = after_final
            .iter()
            .position(|(at, a)| {
                *at == ms(t0, close + 700)
                    && matches!(
                        a,
                        Action::Submit { text, interrupted: false }
                            if text.ends_with("] and keep going with the build please")
                    )
            })
            .unwrap_or_else(|| {
                panic!("E1 close={close}: expected Submit of rest after post-cap Final, got: {after_final:?}")
            });
        assert!(
            stop_idx < cancel_idx && cancel_idx < submit_idx,
            "E1 close={close}: expected StopSpeech ({stop_idx}) < Cancel(None) ({cancel_idx}) < Submit ({submit_idx}), got: {after_final:?}"
        );
        assert_eq!(submits[1].0, ms(t0, close + 700));
        assert!(
            submits[1]
                .1
                .ends_with("] and keep going with the build please"),
            "E1 close={close}: second submit lost or altered words: {:?}",
            submits[1].1
        );
        assert!(
            !submits[1].1.contains("Stop."),
            "E1 close={close}: second submit must not duplicate first: {:?}",
            submits[1].1
        );
        assert!(!submits[1].2);
        assert_eq!(host.policy.state, State::Thinking);
        assert!(host.policy.pending.is_empty());
    }

    #[test]
    fn post_cap_final_before_cap_and_at_cap_plus_200_reaches_submit() {
        // E1 (i): Close and Final arrive together at 1700 + 24988 = 26688 (before
        // cap 27192) -> one Submit with every word.
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        let mut events: Vec<(u64, Input)> = vec![
            (1700, Input::Onset),
            (
                2200,
                Input::Text {
                    utterance: 1,
                    text: "Stop.".into(),
                    is_final: true,
                },
            ),
        ];
        let mut t = 2300u64;
        while t < 26_688 {
            events.push((
                t,
                Input::Text {
                    utterance: 2,
                    text: "and keep going with the build".into(),
                    is_final: false,
                },
            ));
            t += 500;
        }
        events.push((26_688, Input::Close));
        events.push((
            26_688,
            Input::Text {
                utterance: 2,
                text: "and keep going with the build please".into(),
                is_final: true,
            },
        ));
        for (at, input) in events {
            host.step(input, ms(t0, at));
        }
        host.advance_to(ms(t0, 60_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "E1 before cap (26688): expected one submit, got: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 26_688 + 700));
        assert_eq!(
            submits[0].1,
            "[spoken, 25 s, interrupted] Stop. and keep going with the build please"
        );
        assert!(submits[0].2);

        // E1 (ii): Close and Final arrive together at cap + 200 (27392).
        let cap_ms = 1700 + OPEN_GATE_CAP.as_millis() as u64;
        for partials_after_cap in [true, false] {
            for send_turn_started in [false, true] {
                run_e1_post_cap(cap_ms + 200, partials_after_cap, send_turn_started);
            }
        }
    }

    #[test]
    fn post_cap_final_at_cap_plus_3s_reaches_second_submit() {
        // E1 (iii): Close and Final arrive together at cap + 3 s (30192) while Thinking.
        let cap_ms = 1700 + OPEN_GATE_CAP.as_millis() as u64;
        for partials_after_cap in [true, false] {
            for send_turn_started in [false, true] {
                run_e1_post_cap(cap_ms + 3_000, partials_after_cap, send_turn_started);
            }
        }
    }

    #[test]
    fn post_cap_final_during_speaking_reaches_second_submit() {
        // Post-cap final arriving after the agent already started speaking its
        // reply to "Stop." still cuts in and delivers the remaining words once.
        let cap_ms = 1700 + OPEN_GATE_CAP.as_millis() as u64;
        for close in [cap_ms + 200, cap_ms + 3_000] {
            let (mut p, t0) = policy(Sink::Device);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "Stop.".into(),
                    is_final: true,
                },
                ms(t0, 2200),
            );
            host.advance_to(ms(t0, cap_ms + 40));
            host.step(Input::TurnStarted(8), ms(t0, cap_ms + 50));
            host.step(
                Input::Delta("Okay, stopping now.".into()),
                ms(t0, cap_ms + 100),
            );
            host.step(Input::TurnFinished("end_turn".into()), ms(t0, cap_ms + 148));
            let reply_id = host
                .log
                .iter()
                .rev()
                .find_map(|(_, a)| match a {
                    Action::Speak { index, .. } => {
                        let id = SpeechId::new();
                        host.policy.spoken(*index, id);
                        Some(id)
                    }
                    _ => None,
                })
                .expect("expected Speak for reply to Stop.");
            host.step(Input::SpeechStarted(reply_id), ms(t0, cap_ms + 168));
            assert_eq!(host.policy.state, State::Speaking);
            host.step(Input::Close, ms(t0, close));
            host.step(
                Input::Text {
                    utterance: 2,
                    text: "and keep going with the build please".into(),
                    is_final: true,
                },
                ms(t0, close),
            );
            host.advance_to(ms(t0, 60_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                2,
                "post-cap final during Speaking at {close} must submit once: {submits:?}"
            );
            assert_eq!(submits[0].0, ms(t0, cap_ms));
            assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] Stop.");
            assert_eq!(submits[1].0, ms(t0, close + 700));
            assert!(
                submits[1]
                    .1
                    .ends_with(", interrupted] and keep going with the build please"),
                "post-cap final during Speaking at {close}: {:?}",
                submits[1].1
            );
            assert!(submits[1].2);
        }
    }

    #[test]
    fn post_cap_noise_final_does_not_cancel_pause_steer_or_submit() {
        // B1 / Q3 (also pins N11a): a post-cap Close+Final of "", "." or "I" at
        // cap+200 ms or cap+3 s while Thinking, Speaking or Working must not
        // StopSpeech, Cancel, Pause, Steer or produce a second Submit.
        let cap_ms = 1700 + OPEN_GATE_CAP.as_millis() as u64;
        for expected in [State::Thinking, State::Speaking, State::Working] {
            for at in [cap_ms + 200, cap_ms + 3_000] {
                for noise in ["", ".", "I"] {
                    let (mut p, t0) = policy(Sink::Device);
                    let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
                    let mut host = Host::new(p);
                    host.step(Input::Onset, ms(t0, 1700));
                    host.step(
                        Input::Text {
                            utterance: 1,
                            text: "Stop.".into(),
                            is_final: true,
                        },
                        ms(t0, 2200),
                    );
                    let mut t = 2300u64;
                    while t < cap_ms {
                        host.step(
                            Input::Text {
                                utterance: 2,
                                text: "and keep going with the build".into(),
                                is_final: false,
                            },
                            ms(t0, t),
                        );
                        t += 500;
                    }
                    host.advance_to(ms(t0, cap_ms + 40));
                    assert_eq!(host.submits().len(), 1);
                    host.step(Input::TurnStarted(8), ms(t0, cap_ms + 50));
                    match expected {
                        State::Thinking => {}
                        State::Speaking => {
                            host.step(Input::Delta("Okay, stopping.".into()), ms(t0, cap_ms + 100));
                            host.step(Input::BlockEnd, ms(t0, cap_ms + 148));
                            let reply_id = host
                                .log
                                .iter()
                                .rev()
                                .find_map(|(_, a)| match a {
                                    Action::Speak { index, .. } => {
                                        let id = SpeechId::new();
                                        host.policy.spoken(*index, id);
                                        Some(id)
                                    }
                                    _ => None,
                                })
                                .expect("expected Speak for reply to Stop.");
                            host.step(Input::SpeechStarted(reply_id), ms(t0, cap_ms + 168));
                        }
                        State::Working => {
                            host.step(Input::Tools(1), ms(t0, cap_ms + 100));
                        }
                        _ => unreachable!(),
                    }
                    assert_eq!(host.policy.state, expected);
                    let log_before = host.log.len();
                    host.step(Input::Close, ms(t0, at));
                    host.step(
                        Input::Text {
                            utterance: 2,
                            text: noise.into(),
                            is_final: true,
                        },
                        ms(t0, at),
                    );
                    host.advance_to(ms(t0, 60_000));
                    let forbidden: Vec<_> = host.log[log_before..]
                        .iter()
                        .filter(|(_, a)| {
                            matches!(
                                a,
                                Action::StopSpeech
                                    | Action::Cancel(_)
                                    | Action::Pause
                                    | Action::Steer(_)
                                    | Action::Submit { .. }
                            )
                        })
                        .collect();
                    assert!(
                        forbidden.is_empty(),
                        "post-cap noise {noise:?} in {expected:?} at {at} must not StopSpeech/Cancel/Pause/Steer/Submit: {forbidden:?}"
                    );
                    assert_eq!(host.submits().len(), 1);
                    assert_eq!(host.policy.state, expected);
                    assert!(host.policy.pending.is_empty());
                }
            }
        }
    }

    #[test]
    fn post_cap_final_during_working_steers_once() {
        // B2 / Q9 (pins N11b): cap Submit -> TurnStarted -> Tools(1) -> Close+Final
        // at cap+200 ms and cap+3 s yields exactly one Steer with every word, and
        // no second Submit or Cancel.
        let cap_ms = 1700 + OPEN_GATE_CAP.as_millis() as u64;
        for (at, expected_secs) in [(cap_ms + 200, 1u64), (cap_ms + 3_000, 3u64)] {
            let (mut p, t0) = policy(Sink::Device);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "Stop.".into(),
                    is_final: true,
                },
                ms(t0, 2200),
            );
            let mut t = 2300u64;
            while t < cap_ms {
                host.step(
                    Input::Text {
                        utterance: 2,
                        text: "and keep going with the build".into(),
                        is_final: false,
                    },
                    ms(t0, t),
                );
                t += 500;
            }
            host.advance_to(ms(t0, cap_ms + 40));
            assert_eq!(host.submits().len(), 1);
            assert_eq!(host.submits()[0].0, ms(t0, cap_ms));
            assert_eq!(host.submits()[0].1, "[spoken, 1 s, interrupted] Stop.");
            host.step(Input::TurnStarted(8), ms(t0, cap_ms + 50));
            host.step(Input::Tools(1), ms(t0, cap_ms + 100));
            assert_eq!(host.policy.state, State::Working);
            let log_before = host.log.len();
            host.step(Input::Close, ms(t0, at));
            host.step(
                Input::Text {
                    utterance: 2,
                    text: "and keep going with the build please".into(),
                    is_final: true,
                },
                ms(t0, at),
            );
            host.advance_to(ms(t0, 60_000));
            let steers: Vec<(Instant, &str)> = host.log[log_before..]
                .iter()
                .filter_map(|(ts, a)| match a {
                    Action::Steer(s) => Some((*ts, s.as_str())),
                    _ => None,
                })
                .collect();
            assert_eq!(
                steers.len(),
                1,
                "Q9 Working at {at}: expected one Steer, got: {steers:?}"
            );
            assert_eq!(steers[0].0, ms(t0, at));
            assert_eq!(
                steers[0].1,
                format!("[spoken, {expected_secs} s] and keep going with the build please")
            );
            let bad: Vec<_> = host.log[log_before..]
                .iter()
                .filter(|(_, a)| matches!(a, Action::Submit { .. } | Action::Cancel(_)))
                .collect();
            assert!(
                bad.is_empty(),
                "Q9 Working at {at}: must not Submit or Cancel after cap Submit: {bad:?}"
            );
            assert_eq!(host.submits().len(), 1);
            assert_eq!(host.policy.state, State::Working);
            assert!(host.policy.pending.is_empty());
        }
    }

    #[test]
    fn plain_turn_resumed_speech_holds_across_partial_gap_to_close() {
        // P8a (pins MB1w): a plain turn (not in FallbackGrace::Waiting) with a
        // partial gap over 700 ms while the gate is open submits once at 3200
        // with every word.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        let events = vec![
            (0u64, Input::Onset),
            (
                400,
                Input::Text {
                    utterance: 0,
                    text: "check the build".into(),
                    is_final: true,
                },
            ),
            (500, Input::Close),
            (900, Input::Onset),
            (
                1100,
                Input::Text {
                    utterance: 1,
                    text: "and the tests".into(),
                    is_final: false,
                },
            ),
            (2300, Input::Close),
            (
                2500,
                Input::Text {
                    utterance: 1,
                    text: "and the tests".into(),
                    is_final: true,
                },
            ),
        ];
        for (at, input) in events {
            host.step(input, ms(t0, at));
        }
        host.advance_to(ms(t0, 8_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "P8a: plain turn with resumed speech across >700 ms gap must submit once: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 3200));
        assert_eq!(submits[0].1, "[spoken, 3 s] check the build and the tests");
        assert!(!submits[0].2);
    }

    #[test]
    fn pending_punctuated_final_followed_by_noise_onset_close_submits_at_end_of_turn_ms() {
        // L2 / L2r (pins MB2c with talk's real order): pending punctuated final,
        // then noise Onset at 2200 and Close at 2400 with no final (or an empty
        // final at 2400) -> one Submit at Close + end_of_turn_ms (3100), not
        // Close + end_of_turn_punct_ms (2650).
        for empty_final in [false, true] {
            let (p, t0) = policy(Sink::Device);
            let mut host = Host::new(p);
            let mut events = vec![
                (1000u64, Input::Onset),
                (2000, Input::Close),
                (
                    2100,
                    Input::Text {
                        utterance: 0,
                        text: "Check the build.".into(),
                        is_final: true,
                    },
                ),
                (2200, Input::Onset),
                (2400, Input::Close),
            ];
            if empty_final {
                events.push((
                    2400,
                    Input::Text {
                        utterance: 1,
                        text: String::new(),
                        is_final: true,
                    },
                ));
            }
            for (at, input) in events {
                host.step(input, ms(t0, at));
            }
            host.advance_to(ms(t0, 60_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "L2 empty_final={empty_final}: expected one submit: {submits:?}"
            );
            assert_eq!(
                submits[0].0,
                ms(t0, 3100),
                "L2 empty_final={empty_final}: Close ending hold must arm end_of_turn_ms (3100): {submits:?}"
            );
            assert_eq!(submits[0].1, "[spoken, 2 s] Check the build.");
            assert!(!submits[0].2);
        }
    }

    #[test]
    fn post_cap_backchannel_in_thinking_cancels_and_submits() {
        // B1 (BC1): a post-cap Close+Final of "yeah", "okay" or "yes" in Thinking
        // at cap+200 ms or cap+3 s must StopSpeech, Cancel(None), then Submit the
        // word once, in that order (matching the fresh Thinking path).
        let cap_ms = 1700 + OPEN_GATE_CAP.as_millis() as u64;
        for (at, expected_secs) in [(cap_ms + 200, 1u64), (cap_ms + 3_000, 3u64)] {
            for word in ["yeah", "okay", "yes"] {
                let (mut p, t0) = policy(Sink::Device);
                let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
                let mut host = Host::new(p);
                host.step(Input::Onset, ms(t0, 1700));
                host.step(
                    Input::Text {
                        utterance: 1,
                        text: "Stop.".into(),
                        is_final: true,
                    },
                    ms(t0, 2200),
                );
                let mut t = 2300u64;
                while t < cap_ms {
                    host.step(
                        Input::Text {
                            utterance: 2,
                            text: "and keep going with the build".into(),
                            is_final: false,
                        },
                        ms(t0, t),
                    );
                    t += 500;
                }
                host.advance_to(ms(t0, cap_ms + 40));
                assert_eq!(host.submits().len(), 1);
                assert_eq!(host.submits()[0].0, ms(t0, cap_ms));
                assert_eq!(host.submits()[0].1, "[spoken, 1 s, interrupted] Stop.");
                host.step(Input::TurnStarted(8), ms(t0, cap_ms + 50));
                host.step(Input::Close, ms(t0, at));
                assert_eq!(
                    host.policy.state,
                    State::Thinking,
                    "BC1 {word:?} at {at}: expected Thinking before post-cap Final"
                );
                let log_before = host.log.len();
                host.step(
                    Input::Text {
                        utterance: 2,
                        text: word.into(),
                        is_final: true,
                    },
                    ms(t0, at),
                );
                host.advance_to(ms(t0, 60_000));
                let after = &host.log[log_before..];
                let expected_text = format!("[spoken, {expected_secs} s] {word}");
                let stop_idx = after
                    .iter()
                    .position(|(ts, a)| *ts == ms(t0, at) && matches!(a, Action::StopSpeech))
                    .unwrap_or_else(|| {
                        panic!("BC1 {word:?} at {at}: expected StopSpeech, got: {after:?}")
                    });
                let cancel_idx = after
                    .iter()
                    .position(|(ts, a)| *ts == ms(t0, at) && matches!(a, Action::Cancel(None)))
                    .unwrap_or_else(|| {
                        panic!("BC1 {word:?} at {at}: expected Cancel(None), got: {after:?}")
                    });
                let submit_idx = after
                    .iter()
                    .position(|(ts, a)| {
                        *ts == ms(t0, at + 700)
                            && matches!(
                                a,
                                Action::Submit { text, interrupted: false } if text == &expected_text
                            )
                    })
                    .unwrap_or_else(|| {
                        panic!("BC1 {word:?} at {at}: expected Submit {expected_text:?}, got: {after:?}")
                    });
                assert!(
                    stop_idx < cancel_idx && cancel_idx < submit_idx,
                    "BC1 {word:?} at {at}: expected StopSpeech ({stop_idx}) < Cancel(None) ({cancel_idx}) < Submit ({submit_idx}), got: {after:?}"
                );
                let submits = host.submits();
                assert_eq!(
                    submits.len(),
                    2,
                    "BC1 {word:?} at {at}: expected cap Submit + one backchannel Submit, got: {submits:?}"
                );
                assert_eq!(submits[1].0, ms(t0, at + 700));
                assert_eq!(submits[1].1, expected_text);
                assert!(!submits[1].2);
                assert_eq!(host.policy.state, State::Thinking);
                assert!(host.policy.pending.is_empty());
            }
        }
    }

    #[test]
    fn post_cap_backchannel_in_speaking_stays_dropped() {
        // A post-cap Close+Final of "yeah", "okay" or "yes" while the assistant
        // is Speaking its reply is a backchannel: no Pause, StopSpeech,
        // Cancel or Submit, and the reply keeps playing (unlike Thinking,
        // where there is no speech to protect).
        let cap_ms = 1700 + OPEN_GATE_CAP.as_millis() as u64;
        for at in [cap_ms + 200, cap_ms + 3_000] {
            for word in ["yeah", "okay", "yes"] {
                let (mut p, t0) = policy(Sink::Device);
                let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
                let mut host = Host::new(p);
                host.step(Input::Onset, ms(t0, 1700));
                host.step(
                    Input::Text {
                        utterance: 1,
                        text: "Stop.".into(),
                        is_final: true,
                    },
                    ms(t0, 2200),
                );
                let mut t = 2300u64;
                while t < cap_ms {
                    host.step(
                        Input::Text {
                            utterance: 2,
                            text: "and keep going with the build".into(),
                            is_final: false,
                        },
                        ms(t0, t),
                    );
                    t += 500;
                }
                host.advance_to(ms(t0, cap_ms + 40));
                assert_eq!(host.submits().len(), 1);
                assert_eq!(host.submits()[0].1, "[spoken, 1 s, interrupted] Stop.");
                host.step(Input::TurnStarted(8), ms(t0, cap_ms + 50));
                host.step(
                    Input::Delta("Okay, stopping now.".into()),
                    ms(t0, cap_ms + 100),
                );
                host.step(Input::TurnFinished("end_turn".into()), ms(t0, cap_ms + 148));
                let reply_id = host
                    .log
                    .iter()
                    .rev()
                    .find_map(|(_, a)| match a {
                        Action::Speak { index, .. } => {
                            let id = SpeechId::new();
                            host.policy.spoken(*index, id);
                            Some(id)
                        }
                        _ => None,
                    })
                    .expect("expected Speak for reply to Stop.");
                host.step(Input::SpeechStarted(reply_id), ms(t0, cap_ms + 168));
                host.step(Input::Close, ms(t0, at));
                assert_eq!(
                    host.policy.state,
                    State::Speaking,
                    "{word:?} at {at}: expected Speaking before post-cap Final"
                );
                let log_before = host.log.len();
                host.step(
                    Input::Text {
                        utterance: 2,
                        text: word.into(),
                        is_final: true,
                    },
                    ms(t0, at),
                );
                host.advance_to(ms(t0, 60_000));
                let after = &host.log[log_before..];
                assert!(
                    !after.iter().any(|(_, a)| matches!(
                        a,
                        Action::Pause
                            | Action::StopSpeech
                            | Action::Cancel(_)
                            | Action::Submit { .. }
                    )),
                    "{word:?} at {at}: post-cap backchannel in Speaking must stay dropped, got: {after:?}"
                );
                assert_eq!(host.submits().len(), 1, "{word:?} at {at}");
                assert_eq!(host.policy.state, State::Speaking, "{word:?} at {at}");
            }
        }
    }

    #[test]
    fn post_cap_backchannel_in_working_matches_fresh_working_drop() {
        // B1 (Working): a fresh backchannel while Working is dropped (no Steer,
        // Cancel or Submit), and a post-cap Close+Final backchannel in Working
        // does the same.
        for word in ["yeah", "okay", "yes"] {
            // Fresh Working path.
            let (mut p, t0) = thinking();
            p.step(Input::Tools(1), ms(t0, 900));
            assert_eq!(p.state, State::Working);
            p.step(Input::Onset, ms(t0, 2000));
            p.step(Input::Timer(Timer::Hold), ms(t0, 2400));
            p.step(Input::Close, ms(t0, 2500));
            let acts = final_text(&mut p, 1, word, ms(t0, 2600));
            assert!(
                acts.iter().all(|a| matches!(a, Action::Heard { .. })),
                "fresh Working backchannel {word:?} must drop without Steer/Cancel/Submit: {acts:?}"
            );
            assert_eq!(p.state, State::Working);
            assert!(p.pending.is_empty());

            // Post-cap Working path at cap+200 ms and cap+3 s.
            let cap_ms = 1700 + OPEN_GATE_CAP.as_millis() as u64;
            for at in [cap_ms + 200, cap_ms + 3_000] {
                let (mut p, t0) = policy(Sink::Device);
                let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
                let mut host = Host::new(p);
                host.step(Input::Onset, ms(t0, 1700));
                host.step(
                    Input::Text {
                        utterance: 1,
                        text: "Stop.".into(),
                        is_final: true,
                    },
                    ms(t0, 2200),
                );
                let mut t = 2300u64;
                while t < cap_ms {
                    host.step(
                        Input::Text {
                            utterance: 2,
                            text: "and keep going with the build".into(),
                            is_final: false,
                        },
                        ms(t0, t),
                    );
                    t += 500;
                }
                host.advance_to(ms(t0, cap_ms + 40));
                assert_eq!(host.submits().len(), 1);
                host.step(Input::TurnStarted(8), ms(t0, cap_ms + 50));
                host.step(Input::Tools(1), ms(t0, cap_ms + 100));
                assert_eq!(host.policy.state, State::Working);
                let log_before = host.log.len();
                host.step(Input::Close, ms(t0, at));
                host.step(
                    Input::Text {
                        utterance: 2,
                        text: word.into(),
                        is_final: true,
                    },
                    ms(t0, at),
                );
                host.advance_to(ms(t0, 60_000));
                let forbidden: Vec<_> = host.log[log_before..]
                    .iter()
                    .filter(|(_, a)| {
                        matches!(
                            a,
                            Action::StopSpeech
                                | Action::Cancel(_)
                                | Action::Pause
                                | Action::Steer(_)
                                | Action::Submit { .. }
                        )
                    })
                    .collect();
                assert!(
                    forbidden.is_empty(),
                    "post-cap Working backchannel {word:?} at {at} must drop like fresh Working: {forbidden:?}"
                );
                assert_eq!(host.submits().len(), 1);
                assert_eq!(host.policy.state, State::Working);
                assert!(host.policy.pending.is_empty());
            }
        }
    }

    #[test]
    fn plain_turn_noise_open_gate_latency_is_bounded_by_max_open_and_cap() {
        // P8a trade-off measurement: VAD stays open in background noise after a
        // final, then either hits Gate::MAX_OPEN forced Close or the policy cap.
        //
        // (1) Plain turn: final at 400, Close at 500, background noise Onset at
        // 600 (inside EOT window), forced Close at 600 + VAD_MAX_OPEN (15592) ->
        // Submit at 15592 + 700 = 16292 (15892 ms after the final).
        let vad_max_ms = VAD_MAX_OPEN.as_millis() as u64;
        let cap_ms = OPEN_GATE_CAP.as_millis() as u64;
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "check the build".into(),
                is_final: true,
            },
            ms(t0, 400),
        );
        host.step(Input::Close, ms(t0, 500));
        host.step(Input::Onset, ms(t0, 600));
        host.step(Input::Close, ms(t0, 600 + vad_max_ms));
        host.step(
            Input::Text {
                utterance: 1,
                text: String::new(),
                is_final: true,
            },
            ms(t0, 600 + vad_max_ms),
        );
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(submits.len(), 1, "forced Close in noise: {submits:?}");
        assert_eq!(submits[0].0, ms(t0, 600 + vad_max_ms + 700));
        assert_eq!(submits[0].1, "[spoken, 16 s] check the build");

        // (2) Same, with no Close at all (frames stop) -> cap at 600 + OPEN_GATE_CAP
        // (25692 ms after the final).
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "check the build".into(),
                is_final: true,
            },
            ms(t0, 400),
        );
        host.step(Input::Close, ms(t0, 500));
        host.step(Input::Onset, ms(t0, 600));
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(submits.len(), 1, "no Close in noise: {submits:?}");
        assert_eq!(submits[0].0, ms(t0, 600 + cap_ms));
        assert_eq!(submits[0].1, "[spoken, 1 s] check the build");

        // (3) Open-gate early final at 2200 (onset 1700), noise holds gate open
        // until forced Close at 1700 + VAD_MAX_OPEN (16692) -> Submit at 17392
        // (15192 ms after the final).
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(
            Input::Text {
                utterance: 1,
                text: "Stop.".into(),
                is_final: true,
            },
            ms(t0, 2200),
        );
        host.step(Input::Close, ms(t0, 1700 + vad_max_ms));
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(submits.len(), 1, "early final forced Close: {submits:?}");
        assert_eq!(submits[0].0, ms(t0, 1700 + vad_max_ms + 700));
        assert_eq!(submits[0].1, "[spoken, 15 s, interrupted] Stop.");
    }

    #[test]
    fn repeated_onset_without_close_preserves_open_gate_cap() {
        // C1 (probes6.rs c1_two_opens_no_close): onset 1700, final "stop" 2200,
        // repeated Onset 5000 with no Close must not cancel the cap timer.
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(
            Input::Text {
                utterance: 1,
                text: "stop".into(),
                is_final: true,
            },
            ms(t0, 2200),
        );
        host.step(Input::Onset, ms(t0, 5000));
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "C1: repeated Onset without Close must submit once at cap: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 1700) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] stop");
        assert!(submits[0].2);
    }

    #[test]
    fn turn_started_during_eot_window_submits_pending_without_stranding() {
        // P8c (probes8.rs): a TurnStarted inside the 700 ms EOT window of a plain
        // final must submit pending immediately rather than stranding it.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "check the build".into(),
                is_final: true,
            },
            ms(t0, 400),
        );
        host.step(Input::Close, ms(t0, 500));
        host.step(Input::TurnStarted(9), ms(t0, 800));
        host.step(Input::TurnFinished("end_turn".into()), ms(t0, 2000));
        host.advance_to(ms(t0, 30_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "P8c: TurnStarted during 700 ms EOT window must submit pending, not strand it: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 800));
        assert_eq!(submits[0].1, "[spoken, 1 s] check the build");
        assert!(!submits[0].2);
        assert_eq!(host.policy.state, State::Listening);
        assert!(
            host.policy.pending.is_empty(),
            "P8c: pending must be empty after TurnStarted: {:?}",
            host.policy.pending
        );

        // Punctuated final inside the 250 ms EOT window.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "Check the build.".into(),
                is_final: true,
            },
            ms(t0, 400),
        );
        host.step(Input::Close, ms(t0, 450));
        host.step(Input::TurnStarted(9), ms(t0, 550));
        host.step(Input::TurnFinished("end_turn".into()), ms(t0, 2000));
        host.advance_to(ms(t0, 30_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "P8c punct: TurnStarted during 250 ms EOT window must submit pending: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 550));
        assert_eq!(submits[0].1, "[spoken, 1 s] Check the build.");
        assert!(host.policy.pending.is_empty());

        // Closed-partial fallback still inside the 700 ms EOT window (before grace
        // starts): TurnStarted must submit it immediately without stranding or
        // deferring into grace, and a later stale final for u1 must be discarded.
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(Input::Close, ms(t0, 2150));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
            ms(t0, 2200),
        );
        host.step(Input::TurnStarted(9), ms(t0, 2500));
        assert_eq!(host.policy.state, State::Thinking);
        host.step(Input::TurnFinished("end_turn".into()), ms(t0, 4000));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait, stop the build".into(),
                is_final: true,
            },
            ms(t0, 4500),
        );
        host.advance_to(ms(t0, 30_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "P8c closed-partial in EOT window must submit once at TurnStarted: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 2500));
        assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] wait stop");
        assert!(submits[0].2);
        assert!(host.policy.pending.is_empty());
    }

    #[test]
    fn open_gate_partial_without_close_submits_at_bounded_deadline() {
        // C2 (probes6.rs c2_open_gate_partial_frames_stop): barge-in commits on an
        // open-gate partial, then frames stop (no Close, no Final). The partial
        // must be submitted at onset + OPEN_GATE_CAP, and a later stale u1 final
        // must not duplicate it.
        for sink in [Sink::Device, Sink::Client] {
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            host.advance_to(ms(t0, 40_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "C2 {sink:?}: open-gate partial with frames stopped must submit at cap: {submits:?}"
            );
            assert_eq!(submits[0].0, ms(t0, 1700) + OPEN_GATE_CAP);
            assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] wait stop");
            assert!(submits[0].2);
            assert_eq!(host.policy.state, State::Thinking);
            assert!(host.policy.pending.is_empty());

            // Late longer u1 final after cap submit delivers only the unsent words
            // ("the build") via post_cap_open without duplicating "wait stop".
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait, stop the build".into(),
                    is_final: true,
                },
                ms(t0, 41_000),
            );
            host.advance_to(ms(t0, 50_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                2,
                "C2 {sink:?}: late longer u1 final must deliver remaining words: {submits:?}"
            );
            assert_eq!(submits[1].0, ms(t0, 41_700));
            assert_eq!(submits[1].1, "[spoken, 14 s] the build");
            assert!(!submits[1].2);

            // Late u1 final with no additional words beyond the cap-submitted partial
            // must not duplicate the submit.
            let (mut p, t0) = policy(sink);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            host.advance_to(ms(t0, 40_000));
            assert_eq!(host.submits().len(), 1);
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "Wait, stop.".into(),
                    is_final: true,
                },
                ms(t0, 41_000),
            );
            host.advance_to(ms(t0, 50_000));
            assert_eq!(
                host.submits().len(),
                1,
                "C2 {sink:?}: late u1 final with no new words must not duplicate submit"
            );
        }

        // Later partial for the same utterance updates the fallback before frames stop.
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
            ms(t0, 2200),
        );
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait stop the build".into(),
                is_final: false,
            },
            ms(t0, 2700),
        );
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(submits.len(), 1, "C2 updated partial: {submits:?}");
        assert_eq!(submits[0].0, ms(t0, 1700) + OPEN_GATE_CAP);
        assert_eq!(
            submits[0].1,
            "[spoken, 1 s, interrupted] wait stop the build"
        );
        assert!(submits[0].2);

        // Late addition in Thinking with open-gate partial and frames stopped.
        let (p, t0) = thinking();
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
            ms(t0, 2200),
        );
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(submits.len(), 1, "C2 Thinking: {submits:?}");
        assert_eq!(submits[0].0, ms(t0, 1700) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s] wait stop");
        assert!(!submits[0].2);

        // Plain turn in Listening with open-gate partial and frames stopped.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "check the build".into(),
                is_final: false,
            },
            ms(t0, 400),
        );
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(submits.len(), 1, "C2 Listening: {submits:?}");
        assert_eq!(submits[0].0, ms(t0, 0) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s] check the build");
        assert!(!submits[0].2);

        // C4 (probes6.rs): open-gate partial -> Close at 3000 -> with Final at 3600
        // replaces the partial; with no Final falls back after EOT + LATE_FINAL_GRACE.
        for (fin, expected_at, expected_text) in [
            (
                Some(3600u64),
                4300u64,
                "[spoken, 2 s, interrupted] wait, stop the build",
            ),
            (
                None,
                3700 + LATE_FINAL_GRACE.as_millis() as u64,
                "[spoken, 2 s, interrupted] wait stop",
            ),
        ] {
            let (mut p, t0) = policy(Sink::Device);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "wait stop".into(),
                    is_final: false,
                },
                ms(t0, 2200),
            );
            host.step(Input::Close, ms(t0, 3000));
            if let Some(ft) = fin {
                host.step(
                    Input::Text {
                        utterance: 1,
                        text: "wait, stop the build".into(),
                        is_final: true,
                    },
                    ms(t0, ft),
                );
            }
            host.advance_to(ms(t0, 30_000));
            let submits = host.submits();
            assert_eq!(submits.len(), 1, "C4 fin={fin:?}: {submits:?}");
            assert_eq!(submits[0].0, ms(t0, expected_at));
            assert_eq!(submits[0].1, expected_text);
            assert!(submits[0].2);
        }
    }

    #[test]
    fn repeated_onset_without_close_preserves_open_gate_partial_deadline() {
        // C1 + C2: open-gate partial followed by a repeated Onset with no Close
        // must still submit at the original onset + OPEN_GATE_CAP.
        let (mut p, t0) = policy(Sink::Device);
        let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 1700));
        host.step(
            Input::Text {
                utterance: 1,
                text: "wait stop".into(),
                is_final: false,
            },
            ms(t0, 2200),
        );
        host.step(Input::Onset, ms(t0, 5000));
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "C1+C2: repeated Onset without Close must not cancel open-gate partial cap: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 1700) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s, interrupted] wait stop");
        assert!(submits[0].2);
    }

    #[test]
    fn post_cap_turn_started_in_listening_keeps_late_final_words() {
        // Q5b (probes10.rs): cap-forced Submit while gate is still open, reply
        // finishes (back in Listening at cap+1200), TurnStarted at cap+1800,
        // then the open utterance's Close+Final arrives at cap+2500.
        let cap_ms = 1700 + OPEN_GATE_CAP.as_millis() as u64;
        let rest = "and keep going with the build please";
        let setup_to_turn_started = || {
            let (mut p, t0) = policy(Sink::Device);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "Stop.".into(),
                    is_final: true,
                },
                ms(t0, 2200),
            );
            let mut t = 2300u64;
            while t < cap_ms {
                host.step(
                    Input::Text {
                        utterance: 2,
                        text: "and keep going with the build".into(),
                        is_final: false,
                    },
                    ms(t0, t),
                );
                t += 500;
            }
            host.advance_to(ms(t0, cap_ms + 40));
            assert_eq!(host.submits().len(), 1);
            assert_eq!(host.submits()[0].0, ms(t0, cap_ms));
            assert_eq!(host.submits()[0].1, "[spoken, 1 s, interrupted] Stop.");

            host.step(Input::TurnStarted(8), ms(t0, cap_ms + 50));
            host.step(Input::Delta("Okay, stopping.".into()), ms(t0, cap_ms + 100));
            host.step(Input::TurnFinished("end_turn".into()), ms(t0, cap_ms + 148));
            let reply_id = host
                .log
                .iter()
                .rev()
                .find_map(|(_, a)| match a {
                    Action::Speak { index, .. } => {
                        let id = SpeechId::new();
                        host.policy.spoken(*index, id);
                        Some(id)
                    }
                    _ => None,
                })
                .expect("expected Speak for reply to Stop.");
            host.step(Input::SpeechStarted(reply_id), ms(t0, cap_ms + 168));
            host.step(
                Input::SpeechFinished {
                    speech: reply_id,
                    done: true,
                },
                ms(t0, cap_ms + 1200),
            );
            assert_eq!(host.policy.state, State::Listening);
            host.step(Input::TurnStarted(9), ms(t0, cap_ms + 1800));
            assert_eq!(host.policy.state, State::Thinking);
            (host, t0)
        };

        // (1) Typed turn is Thinking when Close+Final arrives at cap+2500 -> one Submit.
        let (mut host, t0) = setup_to_turn_started();
        let log_before = host.log.len();
        host.step(Input::Close, ms(t0, cap_ms + 2500));
        host.step(
            Input::Text {
                utterance: 2,
                text: rest.into(),
                is_final: true,
            },
            ms(t0, cap_ms + 2500),
        );
        host.advance_to(ms(t0, 90_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            2,
            "Q5b Thinking: late Final after TurnStarted in Listening must submit once: {submits:?}"
        );
        assert_eq!(submits[1].0, ms(t0, cap_ms + 3200));
        assert_eq!(submits[1].1, format!("[spoken, 3 s] {rest}"));
        assert!(!submits[1].2);
        assert!(
            host.log[log_before..]
                .iter()
                .any(|(_, a)| matches!(a, Action::Cancel(None))),
            "Q5b Thinking: expected Cancel(None) for typed turn"
        );
        assert!(host.policy.pending.is_empty());

        // (2) Typed turn is Working when Close+Final arrives at cap+2500 -> one Steer.
        let (mut host, t0) = setup_to_turn_started();
        host.step(Input::Tools(1), ms(t0, cap_ms + 1900));
        assert_eq!(host.policy.state, State::Working);
        let log_before = host.log.len();
        host.step(Input::Close, ms(t0, cap_ms + 2500));
        host.step(
            Input::Text {
                utterance: 2,
                text: rest.into(),
                is_final: true,
            },
            ms(t0, cap_ms + 2500),
        );
        host.advance_to(ms(t0, 90_000));
        let steers: Vec<(Instant, &str)> = host.log[log_before..]
            .iter()
            .filter_map(|(ts, a)| match a {
                Action::Steer(s) => Some((*ts, s.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            steers.len(),
            1,
            "Q5b Working: late Final must produce exactly one Steer: {steers:?}"
        );
        assert_eq!(steers[0].0, ms(t0, cap_ms + 2500));
        assert_eq!(steers[0].1, format!("[spoken, 3 s] {rest}"));
        assert_eq!(host.submits().len(), 1);
        assert_eq!(host.policy.state, State::Working);
        assert!(host.policy.pending.is_empty());

        // (3) Typed turn is Speaking when Close+Final arrives at cap+2500 -> one Submit (cut-in).
        let (mut host, t0) = setup_to_turn_started();
        host.step(
            Input::Delta("Working on your typed request.".into()),
            ms(t0, cap_ms + 1900),
        );
        host.step(
            Input::TurnFinished("end_turn".into()),
            ms(t0, cap_ms + 1950),
        );
        let typed_id = host
            .log
            .iter()
            .rev()
            .find_map(|(_, a)| match a {
                Action::Speak { index, .. } => {
                    let id = SpeechId::new();
                    host.policy.spoken(*index, id);
                    Some(id)
                }
                _ => None,
            })
            .expect("expected Speak for typed turn");
        host.step(Input::SpeechStarted(typed_id), ms(t0, cap_ms + 2000));
        assert_eq!(host.policy.state, State::Speaking);
        host.step(Input::Close, ms(t0, cap_ms + 2500));
        host.step(
            Input::Text {
                utterance: 2,
                text: rest.into(),
                is_final: true,
            },
            ms(t0, cap_ms + 2500),
        );
        host.advance_to(ms(t0, 90_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            2,
            "Q5b Speaking: late Final must cut in and submit once: {submits:?}"
        );
        assert_eq!(submits[1].0, ms(t0, cap_ms + 3200));
        assert_eq!(submits[1].1, format!("[spoken, 3 s, interrupted] {rest}"));
        assert!(submits[1].2);
        assert!(host.policy.pending.is_empty());
    }

    #[test]
    fn a1b_mid_utterance_turn_started_finishes_before_final_keeps_full_utterance() {
        // A1b: mid-utterance TurnStarted while gate is open, wake turn finishes
        // before the final arrives. Must not submit early or lose "go home".
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to".into(),
                is_final: false,
            },
            ms(t0, 600),
        );
        host.step(Input::TurnStarted(9), ms(t0, 900));
        host.step(Input::TurnFinished("end_turn".into()), ms(t0, 1000));
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to go".into(),
                is_final: false,
            },
            ms(t0, 1200),
        );
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to go home".into(),
                is_final: true,
            },
            ms(t0, 1500),
        );
        host.step(Input::Close, ms(t0, 1600));
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "A1b: expected one Submit with full utterance: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 2300));
        assert_eq!(submits[0].1, "[spoken, 2 s] I want to go home");
        assert!(!submits[0].2);
        assert_eq!(host.policy.state, State::Thinking);
        assert!(host.policy.pending.is_empty());
    }

    #[test]
    fn a1_mid_utterance_turn_started_still_running_keeps_full_utterance() {
        // A1: mid-utterance TurnStarted while gate is open, wake turn still
        // running (no TurnFinished). Must not submit early or lose "go home".
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want".into(),
                is_final: false,
            },
            ms(t0, 300),
        );
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to".into(),
                is_final: false,
            },
            ms(t0, 600),
        );
        host.step(Input::TurnStarted(9), ms(t0, 900));
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to go".into(),
                is_final: false,
            },
            ms(t0, 1200),
        );
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to go home".into(),
                is_final: true,
            },
            ms(t0, 1500),
        );
        host.step(Input::Close, ms(t0, 1600));
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "A1: expected one Submit with full utterance: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 2300));
        assert_eq!(submits[0].1, "[spoken, 2 s] I want to go home");
        assert!(!submits[0].2);
        assert_eq!(host.policy.state, State::Thinking);
        assert!(host.policy.pending.is_empty());
    }

    #[test]
    fn a1c_resumed_open_utterance_across_turn_started_loses_no_words() {
        // A1c: u0 final + Close pending, user resumes speaking (u1 Onset + partial,
        // gate open), wake TurnStarted arrives mid-u1, then u1 final + Close.
        // Because the gate is open at TurnStarted, policy keeps collecting and
        // delivers both utterances together in one Submit with no words lost.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "check the build".into(),
                is_final: true,
            },
            ms(t0, 400),
        );
        host.step(Input::Close, ms(t0, 500));
        host.step(Input::Onset, ms(t0, 900));
        host.step(
            Input::Text {
                utterance: 1,
                text: "and the".into(),
                is_final: false,
            },
            ms(t0, 1100),
        );
        host.step(Input::TurnStarted(9), ms(t0, 1300));
        host.step(
            Input::Text {
                utterance: 1,
                text: "and the tests".into(),
                is_final: true,
            },
            ms(t0, 1600),
        );
        host.step(Input::Close, ms(t0, 1700));
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "A1c: open gate at TurnStarted keeps collecting into one Submit: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 2400));
        assert_eq!(submits[0].1, "[spoken, 2 s] check the build and the tests");
        assert!(!submits[0].2);
        assert_eq!(host.policy.state, State::Thinking);
        assert!(host.policy.pending.is_empty());
    }

    #[test]
    fn x1_partial_after_close_does_not_arm_open_gate_cap() {
        // X1: talk::chunk() reports Close before the texts of the same chunk,
        // and Live::finish emits partial then final. The partial arriving after
        // Close must not arm the 25 s open-gate cap.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(Input::Close, ms(t0, 800));
        host.step(
            Input::Text {
                utterance: 0,
                text: "yes please".into(),
                is_final: false,
            },
            ms(t0, 800),
        );
        host.step(
            Input::Text {
                utterance: 0,
                text: "yes please".into(),
                is_final: true,
            },
            ms(t0, 800),
        );
        host.advance_to(ms(t0, 40_000));
        let submits = host.submits();
        assert_eq!(submits.len(), 1, "X1: expected one Submit: {submits:?}");
        assert_eq!(
            submits[0].0,
            ms(t0, 1500),
            "X1: must submit at Close + end_of_turn_ms (1500), not OPEN_GATE_CAP: {submits:?}"
        );
        assert_eq!(submits[0].1, "[spoken, 1 s] yes please");
        assert!(!submits[0].2);
        assert_eq!(host.policy.state, State::Thinking);
        assert!(host.policy.pending.is_empty());
    }

    #[test]
    fn c2l_cap_submitted_partial_delivers_remaining_final_words_in_thinking() {
        // C2L: open-gate partial submitted at OPEN_GATE_CAP, then Close + longer
        // final arrives while Thinking. Must deliver only the unsent words ("go home")
        // via late addition, with no duplicate and no loss.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to".into(),
                is_final: false,
            },
            ms(t0, 400),
        );
        host.step(Input::Close, ms(t0, 26_000));
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to go home".into(),
                is_final: true,
            },
            ms(t0, 26_000),
        );
        host.advance_to(ms(t0, 60_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            2,
            "C2L Thinking: cap partial + remaining late final must produce two Submits: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 0) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s] I want to");
        assert!(!submits[0].2);
        assert_eq!(submits[1].0, ms(t0, 26_700));
        assert_eq!(submits[1].1, "[spoken, 1 s] go home");
        assert!(!submits[1].2);
        assert_eq!(host.policy.state, State::Thinking);
        assert!(host.policy.pending.is_empty());
    }

    #[test]
    fn c2lb_cap_submitted_partial_steers_remaining_final_words_in_working() {
        // C2Lb: open-gate partial submitted at OPEN_GATE_CAP, own TurnStarted +
        // Tools(1) puts policy in Working, then Close + longer final arrives.
        // Must emit one Steer with only the unsent words ("go home").
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to".into(),
                is_final: false,
            },
            ms(t0, 400),
        );
        host.step(Input::TurnStarted(10), ms(t0, 25_600));
        host.step(Input::Tools(1), ms(t0, 25_700));
        assert_eq!(host.policy.state, State::Working);
        let log_before = host.log.len();
        host.step(Input::Close, ms(t0, 26_000));
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to go home".into(),
                is_final: true,
            },
            ms(t0, 26_000),
        );
        host.advance_to(ms(t0, 60_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "C2Lb Working: must not Submit a second time: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 0) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s] I want to");
        let steers: Vec<(Instant, &str)> = host.log[log_before..]
            .iter()
            .filter_map(|(ts, a)| match a {
                Action::Steer(s) => Some((*ts, s.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            steers.len(),
            1,
            "C2Lb Working: expected exactly one Steer for remaining words: {steers:?}"
        );
        assert_eq!(steers[0].0, ms(t0, 26_000));
        assert_eq!(steers[0].1, "[spoken, 1 s] go home");
        assert_eq!(host.policy.state, State::Working);
        assert!(host.policy.pending.is_empty());
    }

    #[test]
    fn new_a3_wake_turn_error_or_cancelled_in_listening_keeps_open_gate_utterance() {
        // NEW_a3: mid-utterance TurnStarted while gate is open, then wake turn
        // finishes with "error" or "cancelled" before final arrives. Must not
        // tear down the open-gate utterance or drop "go home".
        for reason in ["error", "cancelled"] {
            let (p, t0) = policy(Sink::Device);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 0));
            host.step(
                Input::Text {
                    utterance: 0,
                    text: "I want to".into(),
                    is_final: false,
                },
                ms(t0, 600),
            );
            host.step(Input::TurnStarted(9), ms(t0, 900));
            host.step(Input::TurnFinished(reason.into()), ms(t0, 1000));
            host.step(
                Input::Text {
                    utterance: 0,
                    text: "I want to go home".into(),
                    is_final: true,
                },
                ms(t0, 1500),
            );
            host.step(Input::Close, ms(t0, 1600));
            host.advance_to(ms(t0, 40_000));
            let submits = host.submits();
            assert_eq!(
                submits.len(),
                1,
                "NEW_a3 ({reason}): expected one Submit with full utterance: {submits:?}"
            );
            assert_eq!(submits[0].0, ms(t0, 2300));
            assert_eq!(submits[0].1, "[spoken, 2 s] I want to go home");
            assert!(!submits[0].2);
            assert_eq!(host.policy.state, State::Thinking);
            assert!(host.policy.pending.is_empty());
        }
    }

    #[test]
    fn own_turn_cancel_or_error_resets_gate_open_and_fallback_state() {
        // Cancel/Error of the user's own turn (not a wake turn deferred in
        // Listening) must reset gate_open, gate_open_until, pending_fallback,
        // fallback_grace, and post_cap_open.
        let cap_ms = OPEN_GATE_CAP.as_millis() as u64;
        for reason in ["cancelled", "error"] {
            // (a) Cap-submitted open-gate utterance in Thinking cancelled/errored.
            let (p, t0) = policy(Sink::Device);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 0));
            host.step(
                Input::Text {
                    utterance: 0,
                    text: "I want to".into(),
                    is_final: false,
                },
                ms(t0, 400),
            );
            host.advance_to(ms(t0, cap_ms + 50));
            assert_eq!(host.policy.state, State::Thinking);
            assert!(host.policy.gate_open);
            assert!(host.policy.post_cap_open.is_some());
            host.step(Input::TurnStarted(10), ms(t0, cap_ms + 100));
            host.step(Input::TurnFinished(reason.into()), ms(t0, cap_ms + 200));
            assert_eq!(host.policy.state, State::Listening);
            assert!(
                !host.policy.gate_open,
                "own turn {reason} must reset gate_open"
            );
            assert!(host.policy.gate_open_until.is_none());
            assert!(host.policy.pending_fallback.is_none());
            assert_eq!(host.policy.fallback_grace, FallbackGrace::Pending);
            assert!(host.policy.post_cap_open.is_none());
            // Subsequent TurnStarted must enter Thinking cleanly (not swallowed).
            host.step(Input::TurnStarted(11), ms(t0, cap_ms + 300));
            assert_eq!(host.policy.state, State::Thinking);

            // (b) External Cancel/Error during Listening without a deferred wake
            // turn (after barge-in commit with gate open) also resets gate_open.
            let (mut p, t0) = policy(Sink::Device);
            let _ids = speaking(&mut p, t0, &["Let me check the release build quickly."]);
            let mut host = Host::new(p);
            host.step(Input::Onset, ms(t0, 1700));
            host.step(
                Input::Text {
                    utterance: 1,
                    text: "stop".into(),
                    is_final: true,
                },
                ms(t0, 2200),
            );
            assert!(host.policy.gate_open);
            assert!(host.policy.gate_open_until.is_some());
            host.step(Input::TurnFinished(reason.into()), ms(t0, 2500));
            assert!(
                !host.policy.gate_open,
                "non-wake {reason} in Listening must reset gate_open"
            );
            assert!(host.policy.gate_open_until.is_none());
        }
    }

    #[test]
    fn new_b3_cap_partial_single_char_tail_in_thinking_is_not_dropped_as_noise() {
        // NEW_b3: cap-submitted partial "change it to" followed by late final
        // "Change it to 5" in Thinking must deliver the 1-char tail "5" rather
        // than dropping it as Noise.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "change it to".into(),
                is_final: false,
            },
            ms(t0, 400),
        );
        host.step(Input::Close, ms(t0, 26_000));
        host.step(
            Input::Text {
                utterance: 0,
                text: "Change it to 5".into(),
                is_final: true,
            },
            ms(t0, 26_000),
        );
        host.advance_to(ms(t0, 60_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            2,
            "NEW_b3: 1-char tail '5' must not be dropped as Noise: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 0) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s] change it to");
        assert!(!submits[0].2);
        assert_eq!(submits[1].0, ms(t0, 26_700));
        assert_eq!(submits[1].1, "[spoken, 1 s] 5");
        assert!(!submits[1].2);
        assert_eq!(host.policy.state, State::Thinking);
        assert!(host.policy.pending.is_empty());

        // Speaking path: 1-char tail "5" must cut in and submit rather than drop in decide().
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "change it to".into(),
                is_final: false,
            },
            ms(t0, 400),
        );
        host.step(Input::TurnStarted(10), ms(t0, 25_600));
        host.step(Input::Delta("Working on that now.".into()), ms(t0, 25_700));
        host.step(Input::BlockEnd, ms(t0, 25_750));
        let reply_id = host
            .log
            .iter()
            .rev()
            .find_map(|(_, a)| match a {
                Action::Speak { index, .. } => {
                    let id = SpeechId::new();
                    host.policy.spoken(*index, id);
                    Some(id)
                }
                _ => None,
            })
            .expect("expected Speak");
        host.step(Input::SpeechStarted(reply_id), ms(t0, 25_800));
        assert_eq!(host.policy.state, State::Speaking);
        host.step(Input::Close, ms(t0, 26_000));
        host.step(
            Input::Text {
                utterance: 0,
                text: "Change it to 5".into(),
                is_final: true,
            },
            ms(t0, 26_000),
        );
        host.advance_to(ms(t0, 60_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            2,
            "NEW_b3 Speaking: 1-char tail '5' must cut in and submit: {submits:?}"
        );
        assert_eq!(submits[1].0, ms(t0, 26_700));
        assert_eq!(submits[1].1, "[spoken, 1 s, interrupted] 5");
        assert!(submits[1].2);
    }

    #[test]
    fn new_b4_cap_partial_backchannel_tail_in_working_is_not_dropped() {
        // NEW_b4: cap-submitted partial "should I ship" followed by late final
        // "should I ship yes" in Working must Steer "yes" rather than dropping
        // it as Backchannel.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "should I ship".into(),
                is_final: false,
            },
            ms(t0, 400),
        );
        host.step(Input::TurnStarted(10), ms(t0, 25_600));
        host.step(Input::Tools(1), ms(t0, 25_700));
        assert_eq!(host.policy.state, State::Working);
        let log_before = host.log.len();
        host.step(Input::Close, ms(t0, 26_000));
        host.step(
            Input::Text {
                utterance: 0,
                text: "should I ship yes".into(),
                is_final: true,
            },
            ms(t0, 26_000),
        );
        host.advance_to(ms(t0, 60_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "NEW_b4: must not Submit a second time: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 0) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s] should I ship");
        let steers: Vec<(Instant, &str)> = host.log[log_before..]
            .iter()
            .filter_map(|(ts, a)| match a {
                Action::Steer(s) => Some((*ts, s.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            steers.len(),
            1,
            "NEW_b4: backchannel tail 'yes' must Steer rather than drop: {steers:?}"
        );
        assert_eq!(steers[0].0, ms(t0, 26_000));
        assert_eq!(steers[0].1, "[spoken, 1 s] yes");
        assert_eq!(host.policy.state, State::Working);
        assert!(host.policy.pending.is_empty());

        // Speaking path: backchannel tail "yes" must cut in and submit rather than drop in decide().
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "should I ship".into(),
                is_final: false,
            },
            ms(t0, 400),
        );
        host.step(Input::TurnStarted(10), ms(t0, 25_600));
        host.step(
            Input::Delta("Checking release status.".into()),
            ms(t0, 25_700),
        );
        host.step(Input::BlockEnd, ms(t0, 25_750));
        let reply_id = host
            .log
            .iter()
            .rev()
            .find_map(|(_, a)| match a {
                Action::Speak { index, .. } => {
                    let id = SpeechId::new();
                    host.policy.spoken(*index, id);
                    Some(id)
                }
                _ => None,
            })
            .expect("expected Speak");
        host.step(Input::SpeechStarted(reply_id), ms(t0, 25_800));
        assert_eq!(host.policy.state, State::Speaking);
        host.step(Input::Close, ms(t0, 26_000));
        host.step(
            Input::Text {
                utterance: 0,
                text: "should I ship yes".into(),
                is_final: true,
            },
            ms(t0, 26_000),
        );
        host.advance_to(ms(t0, 60_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            2,
            "NEW_b4 Speaking: backchannel tail 'yes' must cut in and submit: {submits:?}"
        );
        assert_eq!(submits[1].0, ms(t0, 26_700));
        assert_eq!(submits[1].1, "[spoken, 1 s, interrupted] yes");
        assert!(submits[1].2);
    }

    #[test]
    fn new_a2_empty_open_gate_hold_bounded_by_cap_releases_to_turn() {
        let cap_ms = OPEN_GATE_CAP.as_millis() as u64;

        // (1) Exact NEW_a2 probe: Onset, no partial, TurnStarted(9), Delta,
        // TurnFinished("end_turn"), frames stop, then TurnStarted(10) at 30 s.
        // Hold must expire at OPEN_GATE_CAP and TurnStarted(10) must not be swallowed.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(Input::TurnStarted(9), ms(t0, 200));
        host.step(Input::Delta("Hello there.".into()), ms(t0, 400));
        host.step(Input::TurnFinished("end_turn".into()), ms(t0, 500));
        host.advance_to(ms(t0, cap_ms - 1));
        assert_eq!(host.policy.state, State::Listening);
        assert!(host.policy.gate_open);
        host.advance_to(ms(t0, cap_ms));
        assert!(
            !host.policy.gate_open,
            "NEW_a2: stale gate_open must clear at OPEN_GATE_CAP"
        );
        assert!(host.policy.gate_open_until.is_none());
        assert!(
            host.policy.turn_start.is_none(),
            "NEW_a2: stale turn_start must clear at OPEN_GATE_CAP"
        );
        host.step(Input::TurnStarted(10), ms(t0, 30_000));
        host.advance_to(ms(t0, 60_000));
        assert_eq!(
            host.policy.state,
            State::Thinking,
            "NEW_a2: TurnStarted(10) after cap expiry must enter Thinking"
        );
        assert_eq!(host.policy.ledger.turn, Some(10));
        assert!(host.submits().is_empty());
        assert!(host.policy.turn_start.is_none());

        // (2) Deferred turn still live at OPEN_GATE_CAP releases directly into
        // Thinking at the deadline, and opens window once the turn finishes.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(Input::TurnStarted(9), ms(t0, 200));
        host.advance_to(ms(t0, cap_ms - 1));
        assert_eq!(host.policy.state, State::Listening);
        host.advance_to(ms(t0, cap_ms));
        assert_eq!(
            host.policy.state,
            State::Thinking,
            "NEW_a2 live turn: must release into Thinking at OPEN_GATE_CAP"
        );
        assert!(!host.policy.gate_open);
        assert!(host.policy.turn_start.is_none());
        assert!(!host.policy.window);
        host.step(Input::TurnFinished("end_turn".into()), ms(t0, cap_ms + 500));
        assert_eq!(host.policy.state, State::Listening);
        assert!(
            host.policy.window,
            "NEW_a2 live turn: window must reopen once released turn finishes"
        );

        // (3) Silent deferred turn that finished before cap reopens window at deadline.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(Input::TurnStarted(9), ms(t0, 200));
        host.step(Input::TurnFinished("end_turn".into()), ms(t0, 500));
        host.advance_to(ms(t0, cap_ms));
        assert_eq!(host.policy.state, State::Listening);
        assert!(!host.policy.gate_open);
        assert!(host.policy.turn_start.is_none());
        assert!(
            host.policy.window,
            "NEW_a2 silent turn: window must reopen at OPEN_GATE_CAP"
        );
    }

    #[test]
    fn new_d2_synthetic_final_for_other_utterance_does_not_consume_post_cap_open() {
        // NEW_d2: cap-submitted partial for u0, TurnFinished, TurnStarted(11),
        // then synthetic final for u3 WITHOUT an intervening Onset. post_cap_open
        // carries sent_fallback for u0 so u3 must not consume it or cancel turn 11.
        let (p, t0) = policy(Sink::Device);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "I want to".into(),
                is_final: false,
            },
            ms(t0, 400),
        );
        host.step(Input::TurnFinished("end_turn".into()), ms(t0, 26_000));
        host.step(Input::TurnStarted(11), ms(t0, 30_000));
        let log_before = host.log.len();
        host.step(
            Input::Text {
                utterance: 3,
                text: "something unrelated".into(),
                is_final: true,
            },
            ms(t0, 30_300),
        );
        host.advance_to(ms(t0, 60_000));
        let submits = host.submits();
        assert_eq!(
            submits.len(),
            1,
            "NEW_d2: synthetic u3 final must not produce a second Submit: {submits:?}"
        );
        assert_eq!(submits[0].0, ms(t0, 0) + OPEN_GATE_CAP);
        assert_eq!(submits[0].1, "[spoken, 1 s] I want to");
        let cancels: Vec<_> = host.log[log_before..]
            .iter()
            .filter(|(_, a)| matches!(a, Action::Cancel(_)))
            .collect();
        assert!(
            cancels.is_empty(),
            "NEW_d2: synthetic u3 final must not cancel turn 11: {cancels:?}"
        );
        assert_eq!(host.policy.state, State::Thinking);
        assert!(
            host.policy.post_cap_open.is_some(),
            "NEW_d2: u3 must not consume u0's post_cap_open"
        );
    }

    /// Decode a 48 kHz mono 16-bit PCM WAV file into 16 kHz mono f32 samples (3:1 decimation
    /// with a simple 3-tap box filter, matching the 16 kHz capture path into VAD/STT).
    fn load_cue_wav_16k(name: &str) -> Vec<f32> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../desktop/ui/public/cues")
            .join(name);
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        assert!(bytes.len() >= 44 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE");
        let sr = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
        assert_eq!(sr, 48_000, "{name} must be 48 kHz");
        let pcm = &bytes[44..];
        let samples_48k: Vec<f32> = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0)
            .collect();
        samples_48k
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| (t[0] + t[1] + t[2]) / 3.0)
            .collect()
    }

    #[test]
    fn set_c_cues_do_not_trigger_vad_gate_or_late_addition_cancel_without_mic_mute() {
        // Every Set C cue is well under `barge_in_min_ms` (400 ms), and short broadband ticks
        // cannot hold the 160 ms continuous speech onset run (`Gate::ONSET = 10` frames @ 16 ms)
        // when played through the shared TTS output path (even before hardware AEC removes them).
        let one_shots = [
            ("C-listening.wav", 120u64),
            ("C-sent.wav", 100),
            ("C-thinking.wav", 260),
            ("C-done.wav", 120),
            ("C-error.wav", 220),
            ("C-ended.wav", 140),
        ];
        for (name, expected_ms) in one_shots {
            let pcm16k = load_cue_wav_16k(name);
            let dur_ms = (pcm16k.len() as u64 * 1000) / 16_000;
            assert_eq!(dur_ms, expected_ms, "{name} duration");
            assert!(
                dur_ms < TalkConfig::default().barge_in_min_ms,
                "{name} ({dur_ms} ms) must stay below barge_in_min_ms"
            );

            // Model an unmuted mic receiving a 20 dB AEC-attenuated residual of the cue
            // (typical VPIO ERLE is 15-30 dB) AND verify worst-case frame-energy bursts never
            // sustain 10 consecutive frames above threshold.
            let mut gate = voice::vad::Gate::new();
            let mut edges = Vec::new();
            let padded: Vec<f32> = std::iter::repeat_n(0.0, 16_000 / 2)
                .chain(pcm16k.iter().map(|s| s * 0.1)) // -20 dB AEC residual
                .chain(std::iter::repeat_n(0.0, 16_000))
                .collect();
            for frame in padded.as_chunks::<{ voice::vad::FRAME }>().0 {
                let rms = (frame.iter().map(|x| x * x).sum::<f32>() / frame.len() as f32).sqrt();
                // Conservative upper bound: any frame with residual RMS > 0.01 scored as 1.0.
                let p = if rms > 0.01 { 1.0 } else { 0.0 };
                if let Some(edge) = gate.push(p) {
                    edges.push(edge);
                }
            }
            assert!(
                edges.is_empty(),
                "{name} AEC-residual must not open VAD gate: {edges:?}"
            );
        }

        // Policy-level safety proof (no mic mute): enter `Thinking` (exact moment `C-sent.wav`
        // plays), simulate a worst-case cue-length blip (100 ms, even with a hallucinated word
        // like "you") and confirm `late_addition` NEVER fires `Action::Cancel` or submits text.
        let (p, t0) = policy(Sink::Client);
        let mut host = Host::new(p);
        host.step(Input::Onset, ms(t0, 0));
        host.step(
            Input::Text {
                utterance: 0,
                text: "What is the weather?".into(),
                is_final: true,
            },
            ms(t0, 500),
        );
        host.step(Input::Close, ms(t0, 520));
        host.advance_to(ms(t0, 800));
        assert_eq!(host.policy.state, State::Thinking);
        let log_before = host.log.len();

        // Cue fires at Thinking entry (t = 800 ms) — simulate worst-case 100 ms cue blip
        // leaking into VAD + STT without muting the mic.
        host.step(Input::Onset, ms(t0, 810));
        host.step(
            Input::Text {
                utterance: 1,
                text: "you".into(),
                is_final: false,
            },
            ms(t0, 860),
        );
        host.step(Input::Close, ms(t0, 910));
        host.step(
            Input::Text {
                utterance: 1,
                text: "you".into(),
                is_final: true,
            },
            ms(t0, 930),
        );
        host.advance_to(ms(t0, 3_000));

        let cancels: Vec<_> = host.log[log_before..]
            .iter()
            .filter(|(_, a)| matches!(a, Action::Cancel(_)))
            .collect();
        assert!(
            cancels.is_empty(),
            "Set C cue blip during Thinking must NOT trigger late_addition cancel: {cancels:?}"
        );
        assert_eq!(host.policy.state, State::Thinking);
        assert_eq!(host.submits().len(), 1, "no spurious submit from cue");
    }

    #[test]
    fn set_c_cues_through_real_vad_and_stt_produce_no_transcript_or_cancel() {
        // When the local ONNX models exist (dev machine), run the real TEN-VAD + Nemotron
        // streaming STT (`voice::live::Utterer`) over every Set C WAV — both at full uncancelled
        // level AND at -15 dB AEC residual, plus 4.5 s of `C-thinking-loop.wav` — and pipe any
        // resulting Onset/Close/Text into `Policy` while in `Thinking` to verify zero transcripts
        // and zero `late_addition` cancels with NO mic muting.
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let Some(data_dir) = home.map(|h| h.join(".theuth")) else {
            return;
        };
        let model_dir = data_dir.join("models/nemotron-streaming-en");
        if !model_dir.exists() {
            return;
        }
        let Ok(mut utterer) = voice::live::Utterer::open(&model_dir, &data_dir) else {
            return;
        };

        let loop_16k = load_cue_wav_16k("C-thinking-loop.wav");
        let loop_3x: Vec<f32> = loop_16k
            .iter()
            .cycle()
            .take(loop_16k.len() * 3)
            .map(|s| s * 10.0_f32.powf(-8.0 / 20.0)) // -8 dB loop playback level
            .collect();

        let cases: Vec<(&str, Vec<f32>)> = vec![
            ("C-listening.wav", load_cue_wav_16k("C-listening.wav")),
            ("C-sent.wav", load_cue_wav_16k("C-sent.wav")),
            ("C-thinking.wav", load_cue_wav_16k("C-thinking.wav")),
            ("C-thinking-loop.wav (4.5s @ -8 dB)", loop_3x),
            ("C-done.wav", load_cue_wav_16k("C-done.wav")),
            ("C-error.wav", load_cue_wav_16k("C-error.wav")),
            ("C-ended.wav", load_cue_wav_16k("C-ended.wav")),
        ];

        // Test BOTH uncancelled (1.0x) and AEC-attenuated (-15 dB ≈ 0.178x) through real TEN-VAD + STT.
        for (gain_label, gain) in [
            ("uncancelled 0 dB", 1.0_f32),
            ("AEC residual -15 dB", 0.178_f32),
        ] {
            for (name, pcm) in &cases {
                utterer.reset();
                let (p, t0) = policy(Sink::Client);
                let mut host = Host::new(p);
                // Put Policy into `Thinking` (highest risk state: `late_addition` cancels turn).
                host.step(Input::Onset, ms(t0, 0));
                host.step(
                    Input::Text {
                        utterance: 0,
                        text: "Tell me a story.".into(),
                        is_final: true,
                    },
                    ms(t0, 500),
                );
                host.step(Input::Close, ms(t0, 520));
                host.advance_to(ms(t0, 800));
                assert_eq!(host.policy.state, State::Thinking);
                let log_before = host.log.len();

                // Pad 400 ms leading silence + cue + 1000 ms trailing silence, feed in 20 ms chunks.
                let stream: Vec<f32> = std::iter::repeat_n(0.0, 6_400)
                    .chain(pcm.iter().map(|s| s * gain))
                    .chain(std::iter::repeat_n(0.0, 16_000))
                    .collect();
                let mut t_ms = 800u64;
                let mut texts = Vec::new();
                for chunk in stream.chunks(320) {
                    let was_open = utterer.is_open();
                    let pieces = utterer.chunk(chunk).expect("utterer chunk");
                    let is_open = utterer.is_open();
                    if !was_open && is_open {
                        host.step(Input::Onset, ms(t0, t_ms));
                    }
                    for piece in pieces {
                        if !piece.text.trim().is_empty() {
                            texts.push(piece.text.clone());
                        }
                        host.step(
                            Input::Text {
                                utterance: piece.utterance + 1,
                                text: piece.text,
                                is_final: piece.is_final,
                            },
                            ms(t0, t_ms),
                        );
                    }
                    if was_open && !is_open {
                        host.step(Input::Close, ms(t0, t_ms));
                    }
                    t_ms += 20;
                }
                host.advance_to(ms(t0, t_ms + 1_000));

                let cancels: Vec<_> = host.log[log_before..]
                    .iter()
                    .filter(|(_, a)| matches!(a, Action::Cancel(_)))
                    .collect();
                assert!(
                    texts.is_empty(),
                    "{name} ({gain_label}) produced unexpected transcript: {texts:?}"
                );
                assert!(
                    cancels.is_empty(),
                    "{name} ({gain_label}) triggered late_addition cancel: {cancels:?}"
                );
                assert_eq!(
                    host.policy.state,
                    State::Thinking,
                    "{name} ({gain_label}) left Thinking state"
                );
            }
        }
    }

    #[test]
    fn announce_from_listening_speaks_then_returns_to_listening() {
        let mut policy = Policy::new(TalkConfig::default(), Sink::Client);
        let t0 = Instant::now();
        let _ = policy.start();
        assert_eq!(policy.state, State::Listening);

        let actions = policy.step(Input::Announce("Which branch should I deploy?".into()), t0);
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, Action::Speak { index: 0, .. }))
        );
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, Action::Announced(s) if s.contains("Which branch")))
        );
        assert_eq!(policy.state, State::Thinking);

        let sid = SpeechId::new();
        policy.spoken(0, sid);
        let _ = policy.step(Input::SpeechStarted(sid), t0 + Duration::from_millis(20));
        assert_eq!(policy.state, State::Speaking);

        let _ = policy.step(
            Input::Packet {
                speech: sid,
                seq: 3,
            },
            t0 + Duration::from_millis(150),
        );
        let _ = policy.step(
            Input::SpeechFinished {
                speech: sid,
                done: true,
            },
            t0 + Duration::from_millis(200),
        );
        // Client sink waits for PlayedSeq before returning to Listening.
        assert_eq!(policy.state, State::Speaking);
        let _ = policy.step(
            Input::PlayedSeq {
                seq: 3,
                speech: Some(sid),
            },
            t0 + Duration::from_millis(350),
        );
        assert_eq!(policy.state, State::Listening);

        // If TTS fails, policy recovers back to Listening cleanly.
        let actions2 = policy.step(
            Input::Announce("Try again.".into()),
            t0 + Duration::from_millis(400),
        );
        assert_eq!(policy.state, State::Thinking);
        let idx = actions2
            .iter()
            .find_map(|a| match a {
                Action::Speak { index, .. } => Some(*index),
                _ => None,
            })
            .expect("second announce emits Speak");
        let _ = policy.failed(idx);
        assert_eq!(policy.state, State::Listening);
    }

    /// `Speak` index in `a` reported spoken as a fresh id.
    fn spoke(p: &mut Policy, a: &[Action]) -> SpeechId {
        let index = a
            .iter()
            .find_map(|a| match a {
                Action::Speak { index, .. } => Some(*index),
                _ => None,
            })
            .expect("a Speak");
        let id = SpeechId::new();
        p.spoken(index, id);
        id
    }

    fn status(p: &mut Policy, text: &str, at: Instant) -> Vec<Action> {
        p.step(Input::Status(text.into()), at)
    }

    /// A `set_status` while the turn works is spoken at once as harness speech
    /// (never part of the heard prefix), read as a sentence.
    #[test]
    fn status_is_spoken_at_once_as_harness_speech() {
        let (mut p, t0) = thinking();
        p.step(Input::Tools(1), ms(t0, 900));
        assert_eq!(p.state, State::Working);
        let a = status(&mut p, "Briefing the review agents", ms(t0, 1000));
        let line = "Briefing the review agents.";
        assert_eq!(
            a[..2],
            [
                Action::Speak {
                    index: 0,
                    text: line.into()
                },
                Action::Announced(line.into()),
            ]
        );
        assert!(p.ledger.sentences[0].harness);
        // Snake_case reads with spaces; a line already punctuated is left alone.
        let (mut p, t0) = thinking();
        let a = status(&mut p, "Running cargo_test now?", ms(t0, 1000));
        assert_eq!(said(&a), vec!["Running cargo test now?"]);
    }

    /// Queued behind the sentence playing (never cut off); while one waits, a
    /// newer status replaces the pending one, and only the newest follows.
    #[test]
    fn status_queues_behind_speech_and_the_newest_wins() {
        let (mut p, t0) = thinking();
        let first = playing(&mut p, t0, "Let me look. ");
        let a = status(&mut p, "Reading the talk policy", ms(t0, 1200));
        assert_eq!(said(&a), vec!["Reading the talk policy."]);
        assert!(!a.contains(&Action::StopSpeech));
        spoke(&mut p, &a);
        assert!(said(&status(&mut p, "Running the talk tests", ms(t0, 1300))).is_empty());
        assert!(said(&status(&mut p, "Fixing the failing test", ms(t0, 1400))).is_empty());
        let a = p.step(
            Input::SpeechFinished {
                speech: first,
                done: true,
            },
            ms(t0, 2000),
        );
        assert_eq!(said(&a), vec!["Fixing the failing test."]);
        // The model's next sentence follows its own statuses, in order.
        let a = p.step(Input::Delta("All green. ".into()), ms(t0, 2100));
        assert_eq!(said(&a), vec!["All green."]);

        // Client sink: a sentence synthesized but still playing on the client
        // is still the one being heard.
        let (mut p, t0) = policy(Sink::Client);
        p.step(Input::Onset, t0);
        final_text(&mut p, 0, "Go.", ms(t0, 500));
        p.step(Input::Timer(Timer::EndOfTurn), ms(t0, 750));
        p.step(Input::TurnStarted(7), ms(t0, 800));
        let first = playing(&mut p, t0, "Let me look. ");
        p.step(
            Input::Packet {
                speech: first,
                seq: 3,
            },
            ms(t0, 1150),
        );
        p.step(
            Input::SpeechFinished {
                speech: first,
                done: true,
            },
            ms(t0, 1200),
        );
        let a = status(&mut p, "Reading the talk policy", ms(t0, 1300));
        assert_eq!(said(&a), vec!["Reading the talk policy."]);
        let s1 = spoke(&mut p, &a);
        p.step(Input::SpeechStarted(s1), ms(t0, 1310));
        p.step(Input::Packet { speech: s1, seq: 5 }, ms(t0, 1320));
        p.step(
            Input::SpeechFinished {
                speech: s1,
                done: true,
            },
            ms(t0, 1330),
        );
        assert!(said(&status(&mut p, "Running the talk tests", ms(t0, 1400))).is_empty());
        let a = p.step(
            Input::PlayedSeq {
                seq: 3,
                speech: Some(first),
            },
            ms(t0, 2000),
        );
        assert_eq!(said(&a), vec!["Running the talk tests."]);
    }

    /// A status identical to the last one spoken is skipped; a newest status
    /// equal to it also drops the one pending (it is stale).
    #[test]
    fn status_identical_to_the_last_spoken_is_skipped() {
        let (mut p, t0) = thinking();
        let a = status(&mut p, "Reading the policy", ms(t0, 1000));
        assert_eq!(said(&a), vec!["Reading the policy."]);
        let id = spoke(&mut p, &a);
        p.step(Input::SpeechStarted(id), ms(t0, 1100));
        p.step(
            Input::SpeechFinished {
                speech: id,
                done: true,
            },
            ms(t0, 2000),
        );
        assert!(said(&status(&mut p, "Reading the policy", ms(t0, 2100))).is_empty());
        assert_eq!(
            said(&status(&mut p, "Writing the tests", ms(t0, 2200))),
            vec!["Writing the tests."]
        );

        let (mut p, t0) = thinking();
        let first = playing(&mut p, t0, "Let me look. ");
        let a = status(&mut p, "Reading the policy", ms(t0, 1200));
        spoke(&mut p, &a);
        assert!(said(&status(&mut p, "Running the tests", ms(t0, 1300))).is_empty());
        assert!(said(&status(&mut p, "Reading the policy", ms(t0, 1400))).is_empty());
        let a = p.step(
            Input::SpeechFinished {
                speech: first,
                done: true,
            },
            ms(t0, 2000),
        );
        assert!(said(&a).is_empty());
    }

    /// A barge-in cuts status speech like the reply's: the queue stops, the
    /// pending status is dropped, and none of it is kept as the model's words.
    #[test]
    fn barge_in_drops_status_speech() {
        let (mut p, t0) = thinking();
        let first = playing(&mut p, t0, "Let me look. ");
        let a = status(&mut p, "Reading the policy", ms(t0, 1200));
        spoke(&mut p, &a);
        status(&mut p, "Running the tests", ms(t0, 1300));
        let a = p.commit(Some(Played {
            id: Some(first),
            seq: 1,
            samples: 0,
        }));
        assert!(a.contains(&Action::StopSpeech));
        assert!(a.contains(&Action::Cancel(Some(String::new()))));
        assert_eq!(p.state, State::Listening);
        let a = p.step(
            Input::SpeechFinished {
                speech: first,
                done: false,
            },
            ms(t0, 1500),
        );
        assert!(said(&a).is_empty());
        // The user holds the floor: a status now is not spoken.
        assert!(said(&status(&mut p, "Fixing the test", ms(t0, 1600))).is_empty());
    }

    /// No turn of the talk is running (`Listening`): a status is not spoken.
    #[test]
    fn status_while_listening_is_silent() {
        let (mut p, t0) = policy(Sink::Device);
        p.start();
        assert!(status(&mut p, "Reading the policy", t0).is_empty());
    }

    const SEQ_BROKEN: &str = r#"```json-render
{
  "root": "s",
  "elements": {
    "s": {
      "type": "Sequence",
      "props": {
        "title": "Talk flow",
        "actors": [
          {"id": "a", "label": "Client"},
          {"id": "b", "label": "Engine"}
        ],
        "steps": [
          {"from": "a", "to": "b", "label": "Step \"one\"", "note": "First note. Extra detail."},
          {"from": "b", "to": "a", "label": "Step {two}", "note": "Second note!"},
          {"from": "a", "to": "b", "label": "Step three", "note": "Third note?"}
        ]
      }
    }
  }
}
```"#;

    const SEQ_FIXED: &str = r#"```json-render
{
  "root": "s",
  "elements": {
    "s": {
      "type": "Sequence",
      "props": {
        "title": "Talk flow",
        "actors": [
          {"id": "a", "label": "Client"},
          {"id": "b", "label": "Engine"}
        ],
        "steps": [
          {"from": "a", "to": "b", "label": "Step \"one\"", "note": "First note. Extra detail."},
          {"from": "b", "to": "a", "label": "Step {two}", "note": "Second note!"},
          {"from": "a", "to": "b", "label": "Step three"}
        ]
      }
    }
  }
}
```"#;

    fn speak_all(md: &str, chunk: usize) -> Vec<String> {
        let (mut p, t0) = thinking();
        let mut out: Vec<String> = stream(&mut p, t0, md, chunk)
            .into_iter()
            .flatten()
            .collect();
        out.extend(said(
            &p.step(Input::TurnFinished("end_turn".into()), ms(t0, 5000)),
        ));
        out
    }

    #[test]
    fn visual_fence_only_reply_produces_zero_speech() {
        for chunk in [1, 2, 3, 5, 7, 13, SEQ_FIXED.len()] {
            let spoken = speak_all(SEQ_FIXED, chunk);
            assert!(
                spoken.is_empty(),
                "chunk={chunk}: expected zero speech, got {spoken:?}"
            );
        }
    }

    #[test]
    fn visual_fences_split_over_streaming_chunks_produce_zero_speech() {
        let fences = [
            SEQ_FIXED,
            "```mermaid\nsequenceDiagram\n  A->>B: Hello. World.\n```",
            "```openui\nroot = Card([Text(\"Hello. World.\")])\n```",
            "```model3d\nbox(10, 10, 10)\n```",
        ];
        for fence in fences {
            for chunk in [1, 2, 3, 5, 7] {
                let spoken = speak_all(fence, chunk);
                assert!(
                    spoken.is_empty(),
                    "fence={fence:?} chunk={chunk}: got {spoken:?}"
                );
            }
        }
        // Explicit awkward chunk splits right across opening backticks and language tag.
        let (mut p, t0) = thinking();
        let mut out = Vec::new();
        for (i, d) in [
            "`",
            "``",
            "json",
            "-ren",
            "der\n{\"",
            "root\": \"s\", \"note\": \"First. Second. ",
            "Third.\"\n}",
            "\n``",
            "`",
        ]
        .into_iter()
        .enumerate()
        {
            out.extend(said(
                &p.step(Input::Delta(d.into()), ms(t0, 1000 + i as u64)),
            ));
        }
        out.extend(said(
            &p.step(Input::TurnFinished("end_turn".into()), ms(t0, 2000)),
        ));
        assert!(out.is_empty(), "awkward splits spoke: {out:?}");
    }

    #[test]
    fn prose_around_visual_fence_speaks_only_prose() {
        let with_blanks =
            format!("First sentence. Second sentence.\n\n{SEQ_FIXED}\n\nAfter the diagram.");
        let single_nl =
            format!("First sentence. Second sentence.\n{SEQ_FIXED}\nAfter the diagram.");
        for md in [&with_blanks, &single_nl] {
            for chunk in [1, 3, 7, md.len()] {
                let spoken = speak_all(md, chunk);
                assert_eq!(
                    spoken,
                    vec!["First sentence.", "Second sentence.", "After the diagram."],
                    "chunk={chunk} md={md:?}"
                );
            }
        }
    }

    #[test]
    fn unterminated_visual_fence_at_stream_end_speaks_nothing_of_it() {
        let unterminated = "```json-render\n{\n  \"root\": \"s\",\n  \"elements\": {\"s\": {\"type\": \"Sequence\", \"props\": {\"steps\": [{\"note\": \"One. Two. \"}]}}";
        for chunk in [1, 3, 7, unterminated.len()] {
            let spoken = speak_all(unterminated, chunk);
            assert!(
                spoken.is_empty(),
                "unterminated standalone chunk={chunk}: got {spoken:?}"
            );
        }
        let after_prose = format!("Here is the diagram.\n\n{unterminated}");
        for chunk in [1, 3, 7, after_prose.len()] {
            let spoken = speak_all(&after_prose, chunk);
            assert_eq!(
                spoken,
                vec!["Here is the diagram."],
                "unterminated after prose chunk={chunk}: got {spoken:?}"
            );
        }
    }

    #[test]
    fn surface_error_correction_round_speaks_only_prose() {
        for (reply1, expected) in [
            (
                format!("First sentence. Second sentence.\n\n{SEQ_BROKEN}"),
                vec!["First sentence.", "Second sentence."],
            ),
            (
                format!("First sentence. Second sentence.\n\n{SEQ_BROKEN}\n\nTake a look."),
                vec!["First sentence.", "Second sentence.", "Take a look."],
            ),
        ] {
            let (mut p, t0) = thinking();
            let mut out: Vec<String> = stream(&mut p, t0, &reply1, 7)
                .into_iter()
                .flatten()
                .collect();
            out.extend(said(&p.step(Input::BlockEnd, ms(t0, 3000))));
            out.extend(
                stream(&mut p, ms(t0, 3100), SEQ_FIXED, 7)
                    .into_iter()
                    .flatten(),
            );
            out.extend(said(
                &p.step(Input::TurnFinished("end_turn".into()), ms(t0, 6000)),
            ));
            assert_eq!(out, expected);
        }
    }
}
