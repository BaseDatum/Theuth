//! Native iOS CallKit call transport (Task 2, `01a27913-ee81`).
//!
//! Owns an independent Noise (`theuth-link-1/2/3`) WebSocket connection to the
//! paired remote engine inside its own dedicated Tokio runtime—completely
//! isolated from `ios_engine` and `WKWebView`—so live Talk keeps listening,
//! thinking, and speaking while the iPhone screen is locked or the app is in
//! the background.
//!
//! Compiled on iOS (`target_os = "ios"`) and under `#[cfg(test)]` so the host
//! integration tests verify Noise v1/v2/v3 handshakes, RFC 6455 Ping/Pong,
//! multi-turn `talk_audio` + `played_seq`/`played_speech` streaming, mid-call
//! socket drop + `talk_reattach`, and clean `talk_stop` teardown.

#![allow(dead_code)]

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use link::conn::{MAX_MSG, Reassembler, split};
use link::identity::{
    Identity, MLDSA65_PK_LEN, MLDSA65_SEED_LEN, MLKEM768_PK_LEN, MLKEM768_SEED_LEN, SUBPROTOCOLS,
    b64,
};
use link::initiator;
use link::uplink::{CLOSE_REFUSED, OP_CLOSE, OP_DATA, OP_PRESENCE, device_frame, parse_device};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use snow::{HandshakeState, TransportState};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;

/// Dedicated Tokio runtime for `ios_call`, isolated from `ios_engine` so
/// local engine suspend/shutdown never touches an active system call.
fn call_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("theuth-ios-call")
            .enable_all()
            .build()
            .expect("build ios_call tokio runtime")
    })
}

/// Call audio cue level (`Off` / `Minimal` / `Full`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallCueMode {
    Off,
    Minimal,
    #[default]
    Full,
}

/// Optional opening context passed to `talk_start` when answering a `theuth.needs_you`
/// push notification via the "Call me" action. When omitted, calling behaves identically to
/// standard Talk calls (zero extra parameters sent to `talk_start`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TalkOpenWith {
    /// Make the agent speak what it needs first when the call connects, then listen for the answer.
    NeedsYou {
        /// Attention item identifier from the notification's `theuth.attention` field.
        attention: String,
    },
}

/// Parameters required to open a native Noise session to the paired remote engine.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallLinkConfig {
    /// Relay base URL, e.g. `wss://relay.theuth.io` (or `ws://127.0.0.1:port` in tests).
    pub relay_url: String,
    /// Target engine's base64url X25519 public key (dialed at `/h/<engine_id>`).
    pub engine_id: String,
    /// Human-readable engine name (for CallKit caller label and logs).
    pub engine_name: String,
    /// Target chat session UUID.
    pub session_id: String,
    /// Mono i16 PCM sample rate pushed by native capture (multiple of 50, e.g. 16000 or 48000).
    pub sample_rate: u32,
    /// Base64url (or standard base64) of the device's 32-byte X25519 private scalar.
    pub device_private_b64: String,
    /// Optional 64-byte FIPS 203 ML-KEM-768 seed (base64url/base64).
    #[serde(default)]
    pub device_mlkem_seed_b64: Option<String>,
    /// Optional 32-byte FIPS 204 ML-DSA-65 seed (base64url/base64).
    #[serde(default)]
    pub device_mldsa_seed_b64: Option<String>,
    /// Optional pinned 1,184-byte engine ML-KEM-768 public key (base64url/base64).
    #[serde(default)]
    pub engine_mlkem_pub_b64: Option<String>,
    /// Optional pinned 1,952-byte engine ML-DSA-65 verifying key (base64url/base64).
    #[serde(default)]
    pub engine_mldsa_pub_b64: Option<String>,
    /// Call audio cue mode (`"off" | "minimal" | "full"`, default `"full"`).
    #[serde(default)]
    pub cue_mode: CallCueMode,
    /// Call audio cue volume offset in dB (`-12..=6`, default `0`).
    #[serde(default)]
    pub cue_volume_db: f32,
    /// Optional opening context (`open_with`) for `theuth.needs_you` "Call me" calls.
    #[serde(default, alias = "open_with")]
    pub open_with: Option<TalkOpenWith>,
}

impl fmt::Debug for CallLinkConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallLinkConfig")
            .field("relay_url", &self.relay_url)
            .field("engine_id", &self.engine_id)
            .field("engine_name", &self.engine_name)
            .field("session_id", &self.session_id)
            .field("sample_rate", &self.sample_rate)
            .field("device_private_b64", &"<redacted>")
            .field(
                "device_mlkem_seed_b64",
                &self.device_mlkem_seed_b64.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "device_mldsa_seed_b64",
                &self.device_mldsa_seed_b64.as_ref().map(|_| "<redacted>"),
            )
            .field("has_engine_mlkem_pub", &self.engine_mlkem_pub_b64.is_some())
            .field("has_engine_mldsa_pub", &self.engine_mldsa_pub_b64.is_some())
            .field("cue_mode", &self.cue_mode)
            .field("cue_volume_db", &self.cue_volume_db)
            .field("open_with", &self.open_with)
            .finish()
    }
}

/// Decoded credentials validated before spawning the network task.
pub(crate) struct ParsedLink {
    pub relay_url: String,
    pub engine_pub: [u8; 32],
    pub engine_mlkem_pub: Option<[u8; MLKEM768_PK_LEN]>,
    pub engine_mldsa_pub: Option<[u8; MLDSA65_PK_LEN]>,
    pub identity: Identity,
    pub engine_name: String,
    pub session_id: String,
    pub sample_rate: u32,
    pub open_with: Option<TalkOpenWith>,
}

fn decode_b64_any(s: &str) -> anyhow::Result<Vec<u8>> {
    let trimmed = s.trim();
    URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| STANDARD.decode(trimmed))
        .map_err(|e| anyhow::anyhow!("invalid base64 key material: {e}"))
}

fn decode_fixed<const N: usize>(s: &str, label: &str) -> anyhow::Result<[u8; N]> {
    let bytes = decode_b64_any(s)?;
    bytes
        .try_into()
        .map_err(|v: Vec<u8>| anyhow::anyhow!("{label}: expected {N} bytes, got {}", v.len()))
}

impl CallLinkConfig {
    /// Validate and decode key material into a `link::identity::Identity` and pinned peer keys.
    pub(crate) fn parse(&self) -> anyhow::Result<ParsedLink> {
        if self.sample_rate == 0 || !self.sample_rate.is_multiple_of(50) {
            anyhow::bail!("sample_rate must be a non-zero multiple of 50");
        }
        let engine_pub = decode_fixed::<32>(&self.engine_id, "engine_id")?;
        let device_priv = decode_fixed::<32>(&self.device_private_b64, "device_private")?;
        let mlkem_seed = match self.device_mlkem_seed_b64.as_deref() {
            Some(s) if !s.is_empty() => {
                Some(decode_fixed::<MLKEM768_SEED_LEN>(s, "device_mlkem_seed")?)
            }
            _ => None,
        };
        let mldsa_seed = match self.device_mldsa_seed_b64.as_deref() {
            Some(s) if !s.is_empty() => {
                Some(decode_fixed::<MLDSA65_SEED_LEN>(s, "device_mldsa_seed")?)
            }
            _ => None,
        };
        let identity = match (mlkem_seed.as_ref(), mldsa_seed.as_ref()) {
            (Some(kem), Some(dsa)) => Identity::from_private_and_pq(device_priv, kem, dsa),
            (Some(kem), None) => Identity::from_private_and_mlkem(device_priv, kem),
            (None, _) => Identity::from_private(device_priv),
        };
        let engine_mlkem_pub = match self.engine_mlkem_pub_b64.as_deref() {
            Some(s) if !s.is_empty() => {
                Some(decode_fixed::<MLKEM768_PK_LEN>(s, "engine_mlkem_pub")?)
            }
            _ => None,
        };
        let engine_mldsa_pub = match self.engine_mldsa_pub_b64.as_deref() {
            Some(s) if !s.is_empty() => {
                Some(decode_fixed::<MLDSA65_PK_LEN>(s, "engine_mldsa_pub")?)
            }
            _ => None,
        };
        if engine_mldsa_pub.is_some() && engine_mlkem_pub.is_none() {
            anyhow::bail!("engine_mldsa_pub pinned without engine_mlkem_pub");
        }
        let open_with = match &self.open_with {
            Some(TalkOpenWith::NeedsYou { attention }) => {
                let trimmed = attention.trim();
                if trimmed.is_empty() {
                    anyhow::bail!("open_with.attention must be non-empty");
                }
                Some(TalkOpenWith::NeedsYou {
                    attention: trimmed.to_owned(),
                })
            }
            None => None,
        };
        Ok(ParsedLink {
            relay_url: self.relay_url.trim_end_matches('/').to_owned(),
            engine_pub,
            engine_mlkem_pub,
            engine_mldsa_pub,
            identity,
            engine_name: self.engine_name.clone(),
            session_id: self.session_id.clone(),
            sample_rate: self.sample_rate,
            open_with,
        })
    }
}

/// One 100 ms captured audio chunk plus the native player's heard-prefix cursor.
#[derive(Clone, Debug)]
pub struct AudioFrame {
    /// Little-endian mono `i16` PCM bytes.
    pub pcm_i16_le: Vec<u8>,
    /// Highest `SpeechAudio.seq` finished playing on the native speaker.
    pub played_seq: Option<u32>,
    /// Utterance `SpeechId` that `played_seq` belongs to.
    pub played_speech: Option<String>,
}

/// Events emitted by [`CallSession`] to the Swift audio engine and (when foregrounded) UI mirror.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CallEvent {
    /// Initial handshake + `talk_start` succeeded.
    Connected {
        talk_id: String,
        session_id: String,
        state: String,
    },
    /// Underlying socket dropped; attempting reconnect + `talk_reattach` within the 15 s grace.
    Reconnecting { attempt: u32 },
    /// Reconnected and `talk_reattach` succeeded; streaming resumed.
    Reattached { talk_id: String, state: String },
    /// Raw `TalkEvent` payload (`TalkStarted`, `TalkState`, `Heard`, `Saying`, `Flush`, `TalkFinished`, …).
    TalkEvent { event: serde_json::Value },
    /// `VoiceEvent::SpeechStarted` (client sink).
    SpeechStarted {
        id: String,
        session: String,
        sink: String,
    },
    /// `VoiceEvent::SpeechAudio` — one 80 ms Opus packet for native FIFO playback.
    SpeechAudio {
        id: String,
        session: String,
        seq: u32,
        opus: String,
    },
    /// `VoiceEvent::SpeechFinished`.
    SpeechFinished {
        id: String,
        session: String,
        reason: serde_json::Value,
        sink: String,
    },
    /// The call session ended (user stop, remote `TalkFinished`, or unrecoverable disconnect).
    Ended { reason: String },
}

/// Snapshot returned by `call_status` (for foreground `visibilitychange` re-sync).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallSnapshot {
    pub active: bool,
    pub talk_id: Option<String>,
    pub session_id: Option<String>,
    pub engine_name: Option<String>,
    pub state: String,
    pub muted: bool,
    pub reconnecting: bool,
    pub agent_subtitle: String,
    pub user_subtitle: String,
}

/// Timing knobs (overridable in unit/integration tests).
#[derive(Clone, Copy, Debug)]
pub struct CallTiming {
    pub dial_timeout: Duration,
    pub handshake_timeout: Duration,
    pub reconnect_budget: Duration,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub ping_interval: Duration,
    pub pong_timeout: Duration,
}

impl Default for CallTiming {
    fn default() -> Self {
        Self {
            dial_timeout: Duration::from_secs(10),
            handshake_timeout: Duration::from_secs(8),
            // Slightly past the engine's 15 s grace so a last-second reattach still lands.
            reconnect_budget: Duration::from_secs(16),
            initial_backoff: Duration::from_millis(150),
            max_backoff: Duration::from_millis(1500),
            ping_interval: Duration::from_secs(20),
            pong_timeout: Duration::from_secs(3),
        }
    }
}

/// Live handle to a running native [`CallSession`].
pub struct CallSessionHandle {
    audio_tx: mpsc::Sender<AudioFrame>,
    control_tx: mpsc::UnboundedSender<BriefingControl>,
    net_notify: Arc<Notify>,
    stop: CancellationToken,
    snapshot: Arc<Mutex<CallSnapshot>>,
}

/// 248 Brief me: a headset / AirPods / CallKit control the call forwards to a phone briefing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BriefingControl {
    /// Single press (`MPRemoteCommandCenter.togglePlayPauseCommand`).
    TogglePlayPause,
    /// Explicit play.
    Play,
    /// Explicit pause.
    Pause,
    /// Double press (`nextTrackCommand`).
    Next,
    /// CallKit mute toggled (AirPods press during a call on recent iOS).
    Muted(bool),
}

/// What a [`BriefingControl`] does to the phone briefing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BriefingMove {
    /// Hand the talk back (`talk_set_responder(talk, null)` pauses the briefing, cursor kept).
    Pause,
    /// `briefing_start{resume: true}` then re-attach the talk (it speaks "Picking up — …").
    Resume,
    /// A `skip` button answer; the re-attached talk speaks the confirmation and the next item.
    Skip,
}

/// The move for `control` on a phone briefing in `status` (`BriefingStatus` wire string); `None` = ignore.
/// Unmuting resumes only a briefing that muting paused (`paused_by_mute`), never one paused by voice.
pub(crate) fn briefing_move(
    control: BriefingControl,
    status: &str,
    paused_by_mute: bool,
) -> Option<BriefingMove> {
    let live = matches!(status, "running" | "awaiting_read_back");
    let paused = status == "paused";
    match control {
        BriefingControl::TogglePlayPause if live => Some(BriefingMove::Pause),
        BriefingControl::TogglePlayPause | BriefingControl::Play if paused => {
            Some(BriefingMove::Resume)
        }
        BriefingControl::Pause | BriefingControl::Muted(true) if live => Some(BriefingMove::Pause),
        BriefingControl::Next if live || paused => Some(BriefingMove::Skip),
        BriefingControl::Muted(false) if paused && paused_by_mute => Some(BriefingMove::Resume),
        _ => None,
    }
}

/// The phone briefing `briefing_state(null)` returned: `(id, status)`; `None` when there is none or it belongs
/// to another surface (a paused desktop briefing is not the headset's to resume).
pub(crate) fn phone_briefing(state: &serde_json::Value) -> Option<(String, String)> {
    if state.get("surface").and_then(|v| v.as_str()) != Some("phone") {
        return None;
    }
    let id = state.get("id").and_then(|v| v.as_str())?;
    let status = state.get("status").and_then(|v| v.as_str())?;
    Some((id.to_owned(), status.to_owned()))
}

/// The JSON-RPC calls (method, positional params) that perform `mv` on briefing `id` driven by `talk_id`,
/// in order. Pause/skip go through Talk (contract §7) so the talk stops answering for the briefing.
pub(crate) fn briefing_calls(
    mv: BriefingMove,
    talk_id: &str,
    id: &str,
) -> Vec<(&'static str, serde_json::Value)> {
    let detach = ("talk_set_responder", serde_json::json!([talk_id, null]));
    let resume = (
        "briefing_start",
        serde_json::json!([{ "surface": "phone", "resume": true, "aec": true, "talk": talk_id }]),
    );
    let attach = (
        "talk_set_responder",
        serde_json::json!([talk_id, { "kind": "briefing", "id": id }]),
    );
    match mv {
        BriefingMove::Pause => vec![detach],
        BriefingMove::Resume => vec![resume, attach],
        BriefingMove::Skip => vec![
            detach,
            resume,
            (
                "briefing_answer",
                serde_json::json!([{
                    "briefing": id,
                    "transcript": "skip",
                    "source": "button",
                    "label": "skip",
                }]),
            ),
            attach,
        ],
    }
}

// ---------------------------------------------------------------------------
// Set C call audio cues: embedded 48 kHz mono 16-bit WAVs + pure state machine
// ---------------------------------------------------------------------------

/// Delay before the thinking loop starts (design spec: ~1.2 s).
pub const THINKING_LOOP_DELAY_MS: u64 = 1_200;
/// After 30 s of continuous thinking loop, thin out to one tick every 5 s.
pub const THINKING_LOOP_THIN_AFTER_MS: u64 = 30_000;
/// Interval between single thinned ticks after 30 s.
pub const THINKING_THIN_INTERVAL_MS: u64 = 5_000;
/// Fade-out duration when agent speech begins while the thinking loop is running.
pub const LOOP_FADE_OUT_MS: u32 = 120;
/// Thinking loop plays −8 dB below the one-shot cues (~−22 dBFS at 0 dB offset).
pub const LOOP_RELATIVE_DB: f32 = -8.0;
/// Minimum user cue volume offset in dB.
pub const MIN_CUE_VOLUME_DB: f32 = -12.0;
/// Maximum user cue volume offset in dB.
pub const MAX_CUE_VOLUME_DB: f32 = 6.0;

const C_LISTENING_WAV: &[u8] = include_bytes!("../ui/public/cues/C-listening.wav");
const C_SENT_WAV: &[u8] = include_bytes!("../ui/public/cues/C-sent.wav");
const C_THINKING_WAV: &[u8] = include_bytes!("../ui/public/cues/C-thinking.wav");
const C_THINKING_LOOP_WAV: &[u8] = include_bytes!("../ui/public/cues/C-thinking-loop.wav");
const C_DONE_WAV: &[u8] = include_bytes!("../ui/public/cues/C-done.wav");
const C_ERROR_WAV: &[u8] = include_bytes!("../ui/public/cues/C-error.wav");
const C_ENDED_WAV: &[u8] = include_bytes!("../ui/public/cues/C-ended.wav");

/// Which Set C earcon to play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CueKind {
    Listening,
    Sent,
    Thinking,
    ThinkingLoop,
    /// Single accented tick (first 500 ms of `C-thinking-loop.wav`) for thinned >30 s waits.
    ThinkingTick,
    Done,
    Error,
    Ended,
}

/// Convert a user volume offset in dB (`-12..=6`) to a linear amplitude multiplier.
pub fn cue_db_to_gain(volume_db: f32) -> f32 {
    let clamped = if volume_db.is_finite() {
        volume_db.clamp(MIN_CUE_VOLUME_DB, MAX_CUE_VOLUME_DB)
    } else {
        0.0
    };
    10.0_f32.powf(clamped / 20.0)
}

/// Single-tick WAV sliced from the first 500 ms (24,000 samples @ 48 kHz) of `C-thinking-loop.wav`
/// with a smooth 20 ms cosine fade-out.
fn thinking_tick_wav() -> &'static [u8] {
    static TICK: OnceLock<Vec<u8>> = OnceLock::new();
    TICK.get_or_init(|| {
        const HEADER: usize = 44;
        const SAMPLES: usize = 24_000; // 0.5 s at 48 kHz
        const FADE_OUT: usize = 960; // 20 ms
        let src = C_THINKING_LOOP_WAV;
        let pcm_end = (HEADER + SAMPLES * 2).min(src.len());
        let sample_count = (pcm_end.saturating_sub(HEADER)) / 2;
        let data_bytes = (sample_count * 2) as u32;
        let riff_size = 36 + data_bytes;
        let mut out = Vec::with_capacity(HEADER + data_bytes as usize);
        out.extend_from_slice(&src[..HEADER.min(src.len())]);
        if out.len() >= HEADER {
            out[4..8].copy_from_slice(&riff_size.to_le_bytes());
            out[40..44].copy_from_slice(&data_bytes.to_le_bytes());
        }
        for i in 0..sample_count {
            let off = HEADER + i * 2;
            let s = i16::from_le_bytes([src[off], src[off + 1]]) as f32;
            let from_end = sample_count - 1 - i;
            let env = if from_end < FADE_OUT {
                0.5 - 0.5 * (std::f32::consts::PI * from_end as f32 / FADE_OUT as f32).cos()
            } else {
                1.0
            };
            let v = (s * env).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    })
}

/// Embedded 48 kHz mono 16-bit PCM WAV bytes for `kind`.
pub fn cue_wav_bytes(kind: CueKind) -> &'static [u8] {
    match kind {
        CueKind::Listening => C_LISTENING_WAV,
        CueKind::Sent => C_SENT_WAV,
        CueKind::Thinking => C_THINKING_WAV,
        CueKind::ThinkingLoop => C_THINKING_LOOP_WAV,
        CueKind::ThinkingTick => thinking_tick_wav(),
        CueKind::Done => C_DONE_WAV,
        CueKind::Error => C_ERROR_WAV,
        CueKind::Ended => C_ENDED_WAV,
    }
}

/// Pure commands produced by [`CueStateMachine`] for execution by [`CallController`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CueCommand {
    PlayOneShot { kind: CueKind, gain: f32 },
    StartLoop { gain: f32 },
    StopLoop { fade_ms: u32 },
    ArmThinkingTimer { delay_ms: u64 },
    CancelThinkingTimer,
    ArmThinTimer { delay_ms: u64 },
    CancelThinTimer,
}

/// Pure, deterministic state machine mapping Talk / Call lifecycle events to Set C audio cues.
///
/// Guarantees:
/// - `listening` plays once on call open (and on `Reattached`), in `Full` mode.
/// - `sent` plays on `Listening → Thinking` after `Submitted`, in `Minimal` and `Full`.
/// - `thinking_loop` starts ONLY after 1.2 s (`THINKING_LOOP_DELAY_MS`) of waiting in `Full` mode,
///   thins after 30 s to one quiet tick every 5 s, and stops with a 120 ms fade when speech begins.
/// - `done` plays when returning to `listening` after a completed turn (gated on native playback
///   draining when speech played), never after an interrupt, barge-in, or late-addition cancel.
/// - Nothing ever fires while the user is speaking.
#[derive(Clone, Debug)]
pub struct CueStateMachine {
    mode: CallCueMode,
    gain: f32,
    loop_gain: f32,
    state: String,
    listening_played: bool,
    committed: bool,
    user_speaking: bool,
    user_spoke_in_turn: bool,
    speech_playing: bool,
    pending_done: bool,
    pending_working_cue: bool,
    waiting_for_loop: bool,
    loop_playing: bool,
    thinned: bool,
    terminal_cue_played: bool,
}

impl CueStateMachine {
    pub fn new(mode: CallCueMode, volume_db: f32) -> Self {
        let gain = cue_db_to_gain(volume_db);
        let loop_gain = gain * 10.0_f32.powf(LOOP_RELATIVE_DB / 20.0);
        Self {
            mode,
            gain,
            loop_gain,
            state: "idle".to_owned(),
            listening_played: false,
            committed: false,
            user_speaking: false,
            user_spoke_in_turn: false,
            speech_playing: false,
            pending_done: false,
            pending_working_cue: false,
            waiting_for_loop: false,
            loop_playing: false,
            thinned: false,
            terminal_cue_played: false,
        }
    }

    fn allows_minimal(&self) -> bool {
        matches!(self.mode, CallCueMode::Minimal | CallCueMode::Full)
    }

    fn allows_full(&self) -> bool {
        matches!(self.mode, CallCueMode::Full)
    }

    fn stop_thinking(&mut self, fade_ms: u32, out: &mut Vec<CueCommand>) {
        if self.waiting_for_loop {
            self.waiting_for_loop = false;
            out.push(CueCommand::CancelThinkingTimer);
        }
        if self.loop_playing || self.thinned {
            let was_looping = self.loop_playing;
            self.loop_playing = false;
            self.thinned = false;
            out.push(CueCommand::CancelThinTimer);
            if was_looping {
                out.push(CueCommand::StopLoop { fade_ms });
            }
        }
    }

    fn arm_thinking_loop(&mut self, out: &mut Vec<CueCommand>) {
        if !self.allows_full()
            || self.user_speaking
            || self.speech_playing
            || self.loop_playing
            || self.thinned
            || self.waiting_for_loop
        {
            return;
        }
        self.waiting_for_loop = true;
        out.push(CueCommand::ArmThinkingTimer {
            delay_ms: THINKING_LOOP_DELAY_MS,
        });
    }

    pub fn on_connected(&mut self, state: &str) -> Vec<CueCommand> {
        let mut out = Vec::new();
        self.state = state.to_owned();
        if !self.listening_played && self.allows_full() && !self.user_speaking {
            self.listening_played = true;
            out.push(CueCommand::PlayOneShot {
                kind: CueKind::Listening,
                gain: self.gain,
            });
        }
        out
    }

    pub fn on_reconnecting(&mut self, attempt: u32) -> Vec<CueCommand> {
        let mut out = Vec::new();
        self.stop_thinking(0, &mut out);
        self.pending_done = false;
        self.pending_working_cue = false;
        self.speech_playing = false;
        if attempt == 1 && self.allows_minimal() && !self.user_speaking {
            out.push(CueCommand::PlayOneShot {
                kind: CueKind::Error,
                gain: self.gain,
            });
        }
        out
    }

    pub fn on_reattached(&mut self, state: &str) -> Vec<CueCommand> {
        let mut out = Vec::new();
        self.state = state.to_owned();
        if self.allows_full() && !self.user_speaking {
            self.listening_played = true;
            out.push(CueCommand::PlayOneShot {
                kind: CueKind::Listening,
                gain: self.gain,
            });
        }
        out
    }

    pub fn on_talk_event(&mut self, event: &serde_json::Value) -> Vec<CueCommand> {
        let mut out = Vec::new();
        let Some(kind) = event.get("type").and_then(|v| v.as_str()) else {
            return out;
        };
        match kind {
            "TalkStarted" => {
                self.committed = false;
                self.user_speaking = false;
                self.user_spoke_in_turn = false;
                self.pending_done = false;
                self.pending_working_cue = false;
                self.state = "listening".to_owned();
                if !self.listening_played && self.allows_full() {
                    self.listening_played = true;
                    out.push(CueCommand::PlayOneShot {
                        kind: CueKind::Listening,
                        gain: self.gain,
                    });
                }
            }
            "Heard" => {
                let text = event
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let is_final = event
                    .get("final")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !text.is_empty() {
                    if !is_final {
                        self.user_speaking = true;
                        self.pending_done = false;
                        self.stop_thinking(0, &mut out);
                    } else {
                        self.user_speaking = false;
                    }
                    if matches!(
                        self.state.as_str(),
                        "thinking" | "working" | "speaking" | "holding"
                    ) {
                        self.user_spoke_in_turn = true;
                        self.pending_done = false;
                        self.stop_thinking(0, &mut out);
                    }
                }
            }
            "Submitted" => {
                self.committed = true;
                self.user_speaking = false;
                self.user_spoke_in_turn = false;
                self.pending_done = false;
            }
            "Holding" => {
                self.user_speaking = true;
                self.user_spoke_in_turn = true;
                self.pending_done = false;
                self.pending_working_cue = false;
                self.stop_thinking(0, &mut out);
            }
            "Resumed" => {
                self.user_speaking = false;
                self.user_spoke_in_turn = false;
            }
            "Interrupted" | "Flush" => {
                self.user_spoke_in_turn = true;
                self.pending_done = false;
                self.pending_working_cue = false;
                self.speech_playing = false;
                self.stop_thinking(0, &mut out);
            }
            "Saying" => {
                self.stop_thinking(LOOP_FADE_OUT_MS, &mut out);
            }
            "TalkState" => {
                let Some(next) = event.get("state").and_then(|v| v.as_str()) else {
                    return out;
                };
                let prev = std::mem::replace(&mut self.state, next.to_owned());
                match next {
                    "thinking" => {
                        let was_committed = std::mem::take(&mut self.committed);
                        self.pending_done = false;
                        self.pending_working_cue = false;
                        self.user_spoke_in_turn = false;
                        if prev == "listening" && was_committed {
                            self.user_speaking = false;
                            if self.allows_minimal() {
                                out.push(CueCommand::PlayOneShot {
                                    kind: CueKind::Sent,
                                    gain: self.gain,
                                });
                            }
                            self.arm_thinking_loop(&mut out);
                        } else if prev != "thinking" && prev != "working" {
                            self.arm_thinking_loop(&mut out);
                        }
                    }
                    "working" => {
                        self.committed = false;
                        self.pending_done = false;
                        if prev == "speaking" {
                            if self.speech_playing {
                                self.pending_working_cue = true;
                            } else if !self.user_speaking {
                                if self.allows_full() {
                                    out.push(CueCommand::PlayOneShot {
                                        kind: CueKind::Thinking,
                                        gain: self.gain,
                                    });
                                }
                                self.arm_thinking_loop(&mut out);
                            }
                        } else if prev == "thinking" {
                            // Keep existing 1.2 s timer or running loop alive.
                            self.arm_thinking_loop(&mut out);
                        } else {
                            self.arm_thinking_loop(&mut out);
                        }
                    }
                    "speaking" => {
                        self.committed = false;
                        self.pending_done = false;
                        self.pending_working_cue = false;
                        self.stop_thinking(LOOP_FADE_OUT_MS, &mut out);
                    }
                    "holding" | "interrupted" => {
                        self.committed = false;
                        self.user_speaking = true;
                        self.user_spoke_in_turn = true;
                        self.pending_done = false;
                        self.pending_working_cue = false;
                        self.stop_thinking(0, &mut out);
                    }
                    "listening" => {
                        self.stop_thinking(0, &mut out);
                        self.pending_working_cue = false;
                        let from_active_turn =
                            matches!(prev.as_str(), "speaking" | "thinking" | "working");
                        if from_active_turn && !self.user_speaking && !self.user_spoke_in_turn {
                            if self.speech_playing {
                                self.pending_done = true;
                            } else if self.allows_minimal() {
                                out.push(CueCommand::PlayOneShot {
                                    kind: CueKind::Done,
                                    gain: self.gain,
                                });
                            }
                        }
                        self.user_spoke_in_turn = false;
                    }
                    "idle" => {
                        self.committed = false;
                        self.pending_done = false;
                        self.pending_working_cue = false;
                        self.stop_thinking(0, &mut out);
                    }
                    _ => {}
                }
            }
            "TalkFinished" => {
                self.stop_thinking(0, &mut out);
                self.pending_done = false;
                self.pending_working_cue = false;
                self.speech_playing = false;
                let reason = event
                    .get("reason")
                    .and_then(|r| r.get("reason"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("stopped");
                let is_error = matches!(reason, "error" | "disconnected");
                if !self.terminal_cue_played {
                    if is_error && self.allows_minimal() {
                        self.terminal_cue_played = true;
                        out.push(CueCommand::PlayOneShot {
                            kind: CueKind::Error,
                            gain: self.gain,
                        });
                    } else if !is_error && self.allows_full() {
                        self.terminal_cue_played = true;
                        out.push(CueCommand::PlayOneShot {
                            kind: CueKind::Ended,
                            gain: self.gain,
                        });
                    }
                }
            }
            _ => {}
        }
        out
    }

    pub fn on_speech_audio(&mut self) -> Vec<CueCommand> {
        let mut out = Vec::new();
        self.speech_playing = true;
        self.stop_thinking(LOOP_FADE_OUT_MS, &mut out);
        out
    }

    pub fn on_playing(&mut self, speech: Option<&str>, cut: bool) -> Vec<CueCommand> {
        let mut out = Vec::new();
        if speech.is_some() {
            self.speech_playing = true;
            self.stop_thinking(LOOP_FADE_OUT_MS, &mut out);
            return out;
        }
        self.speech_playing = false;
        if cut {
            self.pending_done = false;
            self.pending_working_cue = false;
            return out;
        }
        if self.pending_done
            && self.state == "listening"
            && !self.user_speaking
            && !self.user_spoke_in_turn
        {
            self.pending_done = false;
            if self.allows_minimal() {
                out.push(CueCommand::PlayOneShot {
                    kind: CueKind::Done,
                    gain: self.gain,
                });
            }
        } else if self.pending_working_cue && self.state == "working" && !self.user_speaking {
            self.pending_working_cue = false;
            if self.allows_full() {
                out.push(CueCommand::PlayOneShot {
                    kind: CueKind::Thinking,
                    gain: self.gain,
                });
            }
            self.arm_thinking_loop(&mut out);
        }
        out
    }

    pub fn on_thinking_timer(&mut self) -> Vec<CueCommand> {
        let mut out = Vec::new();
        if !self.waiting_for_loop {
            return out;
        }
        self.waiting_for_loop = false;
        if matches!(self.state.as_str(), "thinking" | "working")
            && !self.user_speaking
            && !self.speech_playing
            && self.allows_full()
        {
            self.loop_playing = true;
            self.thinned = false;
            out.push(CueCommand::StartLoop {
                gain: self.loop_gain,
            });
            out.push(CueCommand::ArmThinTimer {
                delay_ms: THINKING_LOOP_THIN_AFTER_MS,
            });
        }
        out
    }

    pub fn on_thin_timer(&mut self) -> Vec<CueCommand> {
        let mut out = Vec::new();
        if !matches!(self.state.as_str(), "thinking" | "working")
            || self.user_speaking
            || self.speech_playing
            || !self.allows_full()
        {
            self.loop_playing = false;
            self.thinned = false;
            return out;
        }
        if !self.thinned && self.loop_playing {
            self.loop_playing = false;
            self.thinned = true;
            out.push(CueCommand::StopLoop {
                fade_ms: LOOP_FADE_OUT_MS,
            });
            out.push(CueCommand::ArmThinTimer {
                delay_ms: THINKING_THIN_INTERVAL_MS,
            });
        } else if self.thinned {
            out.push(CueCommand::PlayOneShot {
                kind: CueKind::ThinkingTick,
                gain: self.loop_gain,
            });
            out.push(CueCommand::ArmThinTimer {
                delay_ms: THINKING_THIN_INTERVAL_MS,
            });
        }
        out
    }

    pub fn on_ended(&mut self, reason: &str) -> Vec<CueCommand> {
        let mut out = Vec::new();
        self.stop_thinking(0, &mut out);
        self.pending_done = false;
        self.pending_working_cue = false;
        self.speech_playing = false;
        if !self.terminal_cue_played {
            let normal = matches!(reason, "stopped" | "user_ended");
            if normal && self.allows_full() {
                self.terminal_cue_played = true;
                out.push(CueCommand::PlayOneShot {
                    kind: CueKind::Ended,
                    gain: self.gain,
                });
            } else if !normal && self.allows_minimal() {
                self.terminal_cue_played = true;
                out.push(CueCommand::PlayOneShot {
                    kind: CueKind::Error,
                    gain: self.gain,
                });
            }
        }
        out
    }

    pub fn on_stop_from_app(&mut self) -> Vec<CueCommand> {
        let mut out = Vec::new();
        self.stop_thinking(0, &mut out);
        self.pending_done = false;
        self.pending_working_cue = false;
        if !self.terminal_cue_played && self.allows_full() {
            self.terminal_cue_played = true;
            out.push(CueCommand::PlayOneShot {
                kind: CueKind::Ended,
                gain: self.gain,
            });
        }
        out
    }
}

/// Native CallKit + audio engine bridge implemented by `tauri-plugin-call` on iOS
/// and by a mock in host lifecycle tests.
pub(crate) trait CallAudioBridge: Send + Sync {
    fn start_outgoing(&self, handle_name: &str) -> bool;
    fn report_connected(&self);
    fn end_call(&self);
    fn end_call_remote(&self);
    fn set_muted(&self, muted: bool);
    fn speech_start(&self, id: &str);
    fn speech_audio(&self, id: &str, seq: u32, opus_bytes: &[u8]);
    fn speech_finish(&self, id: &str, ok: bool);
    fn speech_flush(&self);
    fn play_cue(&self, wav_bytes: &[u8], gain: f32, looping: bool);
    fn stop_cue_loop(&self, fade_ms: u32);
    fn stop_cues(&self);
}

/// Thread-safe UI event mirror callback (no-op when `WKWebView` is suspended).
pub(crate) type UiEmitFn = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

/// Unified 1:1 lifecycle coordinator binding `CallAudioBridge` (CallKit + AVAudioEngine)
/// to `CallSession` (Noise WebSocket), with zero `WKWebView` dependency during a live call.
pub(crate) struct CallController {
    bridge: Arc<dyn CallAudioBridge>,
    ui_emit: UiEmitFn,
    active: Mutex<Option<ActiveCall>>,
    next_gen: Mutex<u64>,
}

struct ActiveCall {
    generation: u64,
    handle: CallSessionHandle,
    app_ending: bool,
    cues: CueStateMachine,
    rt: tokio::runtime::Handle,
    thinking_timer: Option<tokio::task::JoinHandle<()>>,
    thin_timer: Option<tokio::task::JoinHandle<()>>,
}

impl ActiveCall {
    fn cancel_timers(&mut self) {
        if let Some(h) = self.thinking_timer.take() {
            h.abort();
        }
        if let Some(h) = self.thin_timer.take() {
            h.abort();
        }
    }
}

impl Drop for ActiveCall {
    fn drop(&mut self) {
        self.cancel_timers();
    }
}

/// Event name emitted to the WebView when foregrounded (best-effort mirror; live calls
/// never depend on the WebView being awake).
pub const CALL_EVENT_NAME: &str = "ios-call-event";

impl CallController {
    pub(crate) fn new(bridge: Arc<dyn CallAudioBridge>, ui_emit: UiEmitFn) -> Arc<Self> {
        Arc::new(Self {
            bridge,
            ui_emit,
            active: Mutex::new(None),
            next_gen: Mutex::new(0),
        })
    }

    pub(crate) fn start_on(
        self: &Arc<Self>,
        rt: &tokio::runtime::Handle,
        config: CallLinkConfig,
        timing: CallTiming,
    ) -> Result<CallSnapshot, String> {
        let engine_name = config.engine_name.clone();
        let session_id = config.session_id.clone();
        let cue_mode = config.cue_mode;
        let cue_volume_db = config.cue_volume_db;

        // Reserve active call slot atomically and prepare the session handle BEFORE calling
        // CallKit `start_outgoing`, so any immediate `on_native_call_failed` callback on
        // another thread sees the active call slot and cancels it cleanly without leaving a
        // zombie `ActiveCall`.
        let (generation, prepared, snap) = {
            let mut active = self.active.lock();
            if active.is_some() {
                return Err("already talking".to_owned());
            }
            let mut g = self.next_gen.lock();
            *g += 1;
            let generation = *g;
            let ctrl = Arc::clone(self);
            let on_event: Arc<dyn Fn(CallEvent) + Send + Sync> = Arc::new(move |ev| {
                ctrl.handle_session_event(generation, ev);
            });
            let (handle, prepared) =
                CallSession::prepare(config, timing, on_event).map_err(|e| e.to_string())?;
            let snap = handle.status();
            *active = Some(ActiveCall {
                generation,
                handle,
                app_ending: false,
                cues: CueStateMachine::new(cue_mode, cue_volume_db),
                rt: rt.clone(),
                thinking_timer: None,
                thin_timer: None,
            });
            (generation, prepared, snap)
        };

        tracing::info!(
            generation,
            %engine_name,
            %session_id,
            "ios_call: starting CallKit outgoing call"
        );

        if !self.bridge.start_outgoing(&engine_name) {
            let mut guard = self.active.lock();
            if guard.as_ref().is_some_and(|a| a.generation == generation)
                && let Some(old) = guard.take()
            {
                old.handle.stop();
            }
            return Err("call already active".to_owned());
        }

        prepared.spawn_on(rt);
        Ok(snap)
    }

    pub(crate) fn start(self: &Arc<Self>, config: CallLinkConfig) -> Result<CallSnapshot, String> {
        self.start_on(call_runtime().handle(), config, CallTiming::default())
    }

    fn run_cue_step(
        self: &Arc<Self>,
        generation: Option<u64>,
        step: impl FnOnce(&mut CueStateMachine) -> Vec<CueCommand>,
    ) {
        let cmds = {
            let mut guard = self.active.lock();
            let Some(active) = guard.as_mut() else {
                return;
            };
            if let Some(expected_gen) = generation
                && active.generation != expected_gen
            {
                return;
            }
            let cmds = step(&mut active.cues);
            let active_gen = active.generation;
            for cmd in &cmds {
                match *cmd {
                    CueCommand::ArmThinkingTimer { delay_ms } => {
                        if let Some(old) = active.thinking_timer.take() {
                            old.abort();
                        }
                        let ctrl = Arc::clone(self);
                        active.thinking_timer = Some(active.rt.spawn(async move {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            ctrl.on_thinking_timer(active_gen);
                        }));
                    }
                    CueCommand::CancelThinkingTimer => {
                        if let Some(old) = active.thinking_timer.take() {
                            old.abort();
                        }
                    }
                    CueCommand::ArmThinTimer { delay_ms } => {
                        if let Some(old) = active.thin_timer.take() {
                            old.abort();
                        }
                        let ctrl = Arc::clone(self);
                        active.thin_timer = Some(active.rt.spawn(async move {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            ctrl.on_thin_timer(active_gen);
                        }));
                    }
                    CueCommand::CancelThinTimer => {
                        if let Some(old) = active.thin_timer.take() {
                            old.abort();
                        }
                    }
                    CueCommand::PlayOneShot { .. }
                    | CueCommand::StartLoop { .. }
                    | CueCommand::StopLoop { .. } => {}
                }
            }
            cmds
        };
        self.dispatch_bridge_cues(&cmds);
    }

    fn dispatch_bridge_cues(&self, cmds: &[CueCommand]) {
        for cmd in cmds {
            match *cmd {
                CueCommand::PlayOneShot { kind, gain } => {
                    self.bridge.play_cue(cue_wav_bytes(kind), gain, false);
                }
                CueCommand::StartLoop { gain } => {
                    self.bridge
                        .play_cue(cue_wav_bytes(CueKind::ThinkingLoop), gain, true);
                }
                CueCommand::StopLoop { fade_ms } => {
                    self.bridge.stop_cue_loop(fade_ms);
                }
                CueCommand::ArmThinkingTimer { .. }
                | CueCommand::CancelThinkingTimer
                | CueCommand::ArmThinTimer { .. }
                | CueCommand::CancelThinTimer => {}
            }
        }
    }

    fn on_thinking_timer(self: &Arc<Self>, generation: u64) {
        self.run_cue_step(Some(generation), |sm| sm.on_thinking_timer());
    }

    fn on_thin_timer(self: &Arc<Self>, generation: u64) {
        self.run_cue_step(Some(generation), |sm| sm.on_thin_timer());
    }

    fn handle_session_event(self: &Arc<Self>, generation: u64, ev: CallEvent) {
        match ev {
            CallEvent::Connected {
                talk_id,
                session_id,
                state,
            } => {
                tracing::info!(generation, %talk_id, %session_id, %state, "ios_call: connected");
                self.bridge.report_connected();
                self.run_cue_step(Some(generation), |sm| sm.on_connected(&state));
                (self.ui_emit)(
                    CALL_EVENT_NAME,
                    serde_json::json!({
                        "kind": "connected",
                        "talkId": talk_id,
                        "sessionId": session_id,
                        "state": state,
                    }),
                );
            }
            CallEvent::Reconnecting { attempt } => {
                self.run_cue_step(Some(generation), |sm| sm.on_reconnecting(attempt));
                (self.ui_emit)(
                    CALL_EVENT_NAME,
                    serde_json::json!({
                        "kind": "reconnecting",
                        "attempt": attempt,
                    }),
                );
            }
            CallEvent::Reattached { talk_id, state } => {
                self.run_cue_step(Some(generation), |sm| sm.on_reattached(&state));
                (self.ui_emit)(
                    CALL_EVENT_NAME,
                    serde_json::json!({
                        "kind": "reattached",
                        "talkId": talk_id,
                        "state": state,
                    }),
                );
            }
            CallEvent::TalkEvent { event } => {
                if event.get("type").and_then(|v| v.as_str()) == Some("Flush") {
                    self.bridge.speech_flush();
                }
                self.run_cue_step(Some(generation), |sm| sm.on_talk_event(&event));
                (self.ui_emit)(
                    CALL_EVENT_NAME,
                    serde_json::json!({
                        "kind": "talk_event",
                        "event": event,
                    }),
                );
            }
            CallEvent::SpeechStarted { id, session, sink } => {
                tracing::info!(generation, speech_id = %id, %sink, "ios_call: SpeechStarted -> native engine");
                self.bridge.speech_start(&id);
                (self.ui_emit)(
                    CALL_EVENT_NAME,
                    serde_json::json!({
                        "kind": "speech_started",
                        "id": id,
                        "session": session,
                        "sink": sink,
                    }),
                );
            }
            CallEvent::SpeechAudio { id, seq, opus, .. } => {
                // Decode base64 Opus in Rust and hand straight to native Swift AVAudioPlayerNode
                // without crossing WKWebView IPC.
                match STANDARD.decode(&opus) {
                    Ok(bytes) => {
                        if seq == 0 {
                            tracing::info!(
                                generation,
                                speech_id = %id,
                                bytes = bytes.len(),
                                "ios_call: first SpeechAudio packet -> native engine"
                            );
                        }
                        self.run_cue_step(Some(generation), |sm| sm.on_speech_audio());
                        self.bridge.speech_audio(&id, seq, &bytes);
                    }
                    Err(e) => {
                        tracing::warn!(
                            generation,
                            speech_id = %id,
                            seq,
                            error = %e,
                            "ios_call: failed to base64-decode SpeechAudio opus"
                        );
                    }
                }
            }
            CallEvent::SpeechFinished {
                id,
                session,
                reason,
                sink,
            } => {
                let ok = reason.get("reason").and_then(|v| v.as_str()) == Some("done");
                self.bridge.speech_finish(&id, ok);
                (self.ui_emit)(
                    CALL_EVENT_NAME,
                    serde_json::json!({
                        "kind": "speech_finished",
                        "id": id,
                        "session": session,
                        "reason": reason,
                        "sink": sink,
                    }),
                );
            }
            CallEvent::Ended { reason } => {
                let (end_remote, cmds) = {
                    let mut guard = self.active.lock();
                    if guard.as_ref().is_some_and(|a| a.generation == generation) {
                        let mut old = guard.take().expect("checked");
                        old.cancel_timers();
                        let cmds = old.cues.on_ended(&reason);
                        (!old.app_ending, cmds)
                    } else {
                        (false, Vec::new())
                    }
                };
                self.dispatch_bridge_cues(&cmds);
                if end_remote {
                    self.bridge.end_call_remote();
                }
                (self.ui_emit)(
                    CALL_EVENT_NAME,
                    serde_json::json!({
                        "kind": "ended",
                        "reason": reason,
                    }),
                );
            }
        }
    }

    pub(crate) fn stop_from_app(&self) {
        let (had_active, cmds) = {
            let mut guard = self.active.lock();
            let Some(active) = guard.as_mut() else {
                return;
            };
            active.app_ending = true;
            active.cancel_timers();
            let cmds = active.cues.on_stop_from_app();
            active.handle.stop();
            (guard.take().is_some(), cmds)
        };
        self.dispatch_bridge_cues(&cmds);
        if had_active {
            self.bridge.end_call();
        }
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        if let Some(active) = self.active.lock().as_ref() {
            active.handle.set_muted(muted);
        }
        self.bridge.set_muted(muted);
    }

    pub(crate) fn status(&self) -> CallSnapshot {
        self.active
            .lock()
            .as_ref()
            .map(|a| a.handle.status())
            .unwrap_or_default()
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
            .lock()
            .as_ref()
            .is_some_and(|a| !a.handle.is_stopped() && a.handle.status().active)
    }

    pub(crate) fn on_native_audio(
        &self,
        pcm_i16_le: Vec<u8>,
        played_seq: Option<u32>,
        played_speech: Option<String>,
    ) {
        if let Some(active) = self.active.lock().as_ref() {
            active.handle.push_audio(AudioFrame {
                pcm_i16_le,
                played_seq,
                played_speech,
            });
        }
    }

    pub(crate) fn on_native_user_ended(&self) {
        let active = self.active.lock().take();
        if let Some(mut a) = active {
            a.cancel_timers();
            a.handle.stop();
            self.bridge.stop_cues();
            (self.ui_emit)(
                CALL_EVENT_NAME,
                serde_json::json!({
                    "kind": "ended",
                    "reason": "user_ended",
                }),
            );
        }
    }

    pub(crate) fn on_native_mute_changed(&self, muted: bool) {
        if let Some(active) = self.active.lock().as_ref() {
            active.handle.set_muted(muted);
            active
                .handle
                .briefing_control(BriefingControl::Muted(muted));
        }
        (self.ui_emit)(
            CALL_EVENT_NAME,
            serde_json::json!({
                "kind": "mute_changed",
                "muted": muted,
            }),
        );
    }

    /// Headset / AirPods remote command (248): forwarded to the session, which maps it onto a phone briefing.
    pub(crate) fn on_native_remote(&self, control: BriefingControl) {
        if let Some(active) = self.active.lock().as_ref() {
            active.handle.briefing_control(control);
        }
    }

    pub(crate) fn on_native_hold_changed(&self, held: bool) {
        (self.ui_emit)(
            CALL_EVENT_NAME,
            serde_json::json!({
                "kind": "hold_changed",
                "held": held,
            }),
        );
    }

    pub(crate) fn on_native_call_failed(&self) {
        let active = self.active.lock().take();
        tracing::warn!(
            had_active = active.is_some(),
            "ios_call: native CallKit call_failed"
        );
        if let Some(mut a) = active {
            a.cancel_timers();
            a.handle.stop();
            self.bridge.stop_cues();
            (self.ui_emit)(
                CALL_EVENT_NAME,
                serde_json::json!({
                    "kind": "ended",
                    "reason": "call_failed",
                }),
            );
        }
    }

    pub(crate) fn on_native_audio_activated(&self) {
        tracing::info!(
            active = self.active.lock().is_some(),
            "ios_call: CallKit AVAudioSession activated"
        );
        (self.ui_emit)(
            CALL_EVENT_NAME,
            serde_json::json!({
                "kind": "audio_activated",
            }),
        );
    }

    pub(crate) fn on_native_audio_deactivated(&self) {
        tracing::info!(
            active = self.active.lock().is_some(),
            "ios_call: CallKit AVAudioSession deactivated"
        );
        (self.ui_emit)(
            CALL_EVENT_NAME,
            serde_json::json!({
                "kind": "audio_deactivated",
            }),
        );
    }

    pub(crate) fn on_native_network_change(&self) {
        if let Some(active) = self.active.lock().as_ref() {
            active.handle.notify_network_change();
        }
    }

    pub(crate) fn on_native_playing(self: &Arc<Self>, speech: Option<String>, cut: bool) {
        self.run_cue_step(None, |sm| sm.on_playing(speech.as_deref(), cut));
        (self.ui_emit)(
            CALL_EVENT_NAME,
            serde_json::json!({
                "kind": "playing",
                "speech": speech,
                "cut": cut,
            }),
        );
    }
}

// ---------------------------------------------------------------------------
// iOS Tauri bridge + C-ABI callbacks (`tauri-plugin-call`)
// ---------------------------------------------------------------------------

#[cfg(target_os = "ios")]
mod ios_bridge {
    use std::ffi::{c_char, c_void};
    use std::sync::{Arc, OnceLock};

    use tauri::{AppHandle, Emitter};
    use tauri_plugin_call::models::{NativeCallAction, RemoteCommand};
    use tauri_plugin_call::native;

    use super::{BriefingControl, CALL_EVENT_NAME, CallAudioBridge, CallController};

    struct IosCallBridge;

    impl CallAudioBridge for IosCallBridge {
        fn start_outgoing(&self, handle_name: &str) -> bool {
            native::start_outgoing(handle_name)
        }
        fn report_connected(&self) {
            native::report_connected();
        }
        fn end_call(&self) {
            native::end_call();
        }
        fn end_call_remote(&self) {
            native::end_call_remote();
        }
        fn set_muted(&self, muted: bool) {
            native::set_muted(muted);
        }
        fn speech_start(&self, id: &str) {
            native::speech_start(id);
        }
        fn speech_audio(&self, id: &str, seq: u32, opus_bytes: &[u8]) {
            native::speech_audio(id, seq, opus_bytes);
        }
        fn speech_finish(&self, id: &str, ok: bool) {
            native::speech_finish(id, ok);
        }
        fn speech_flush(&self) {
            native::speech_flush();
        }
        fn play_cue(&self, wav_bytes: &[u8], gain: f32, looping: bool) {
            native::play_cue(wav_bytes, gain, looping);
        }
        fn stop_cue_loop(&self, fade_ms: u32) {
            native::stop_cue_loop(fade_ms);
        }
        fn stop_cues(&self) {
            native::stop_cues();
        }
    }

    static CONTROLLER: OnceLock<Arc<CallController>> = OnceLock::new();

    unsafe extern "C" fn on_audio_cb(
        _ctx: *mut c_void,
        pcm_ptr: *const u8,
        pcm_len: usize,
        played_seq: i32,
        played_speech: *const c_char,
    ) {
        let Some(ctrl) = CONTROLLER.get() else {
            return;
        };
        if pcm_ptr.is_null() || pcm_len == 0 {
            return;
        }
        let pcm = unsafe { std::slice::from_raw_parts(pcm_ptr, pcm_len) }.to_vec();
        let seq = (played_seq >= 0).then_some(played_seq as u32);
        let speech = unsafe { native::cstr_opt(played_speech) };
        ctrl.on_native_audio(pcm, seq, speech);
    }

    unsafe extern "C" fn on_action_cb(_ctx: *mut c_void, action: i32, arg: i32) {
        let Some(ctrl) = CONTROLLER.get() else {
            return;
        };
        match native::decode_action(action) {
            Some(NativeCallAction::UserEnded) => ctrl.on_native_user_ended(),
            Some(NativeCallAction::RemoteCommand) => {
                let control = match RemoteCommand::from_raw(arg) {
                    Some(RemoteCommand::TogglePlayPause) => BriefingControl::TogglePlayPause,
                    Some(RemoteCommand::Play) => BriefingControl::Play,
                    Some(RemoteCommand::Pause) => BriefingControl::Pause,
                    Some(RemoteCommand::NextTrack) => BriefingControl::Next,
                    None => return,
                };
                ctrl.on_native_remote(control);
            }
            Some(NativeCallAction::MuteChanged) => ctrl.on_native_mute_changed(arg != 0),
            Some(NativeCallAction::HoldChanged) => ctrl.on_native_hold_changed(arg != 0),
            Some(NativeCallAction::CallFailed) => ctrl.on_native_call_failed(),
            Some(NativeCallAction::AudioActivated) => ctrl.on_native_audio_activated(),
            Some(NativeCallAction::AudioDeactivated) => ctrl.on_native_audio_deactivated(),
            None => {}
        }
    }

    unsafe extern "C" fn on_network_cb(_ctx: *mut c_void, satisfied: i32) {
        let Some(ctrl) = CONTROLLER.get() else {
            return;
        };
        tracing::info!(
            satisfied = (satisfied != 0),
            "ios_call: NWPathMonitor path changed"
        );
        if satisfied != 0 {
            ctrl.on_native_network_change();
        }
    }

    unsafe extern "C" fn on_playing_cb(_ctx: *mut c_void, speech_id: *const c_char, cut: i32) {
        let Some(ctrl) = CONTROLLER.get() else {
            return;
        };
        let speech = unsafe { native::cstr_opt(speech_id) };
        ctrl.on_native_playing(speech, cut != 0);
    }

    /// Initialize the process-wide iOS CallKit ↔ `ios_call` controller and register C-ABI callbacks.
    pub fn init(app: &AppHandle) {
        let app_emit = app.clone();
        let _ = CONTROLLER.get_or_init(|| {
            CallController::new(
                Arc::new(IosCallBridge),
                Arc::new(move |event_name, payload| {
                    // Every end path of the call (user, remote, failure, app) reports here: the
                    // audio Live Activity follows the CallKit audio session from this one place.
                    if event_name == CALL_EVENT_NAME {
                        match payload.get("kind").and_then(|k| k.as_str()) {
                            Some("audio_activated") => crate::ios_live_activity::resume_call(),
                            Some("audio_deactivated") => {
                                crate::ios_live_activity::release_call(false)
                            }
                            Some("ended") => crate::ios_live_activity::release_call(true),
                            _ => {}
                        }
                    }
                    // Best-effort mirror to WKWebView when foregrounded; never blocks or fails the call.
                    let _ = app_emit.emit(event_name, payload);
                }),
            )
        });
        unsafe {
            native::register_callbacks(
                std::ptr::null_mut(),
                on_audio_cb,
                on_action_cb,
                on_network_cb,
                on_playing_cb,
            );
        }
    }

    /// Whether an active CallKit Talk session is running.
    pub fn is_call_active() -> bool {
        CONTROLLER.get().is_some_and(|c| c.is_active())
    }

    /// Cleanly end any active CallKit session on app exit.
    pub fn shutdown() {
        if let Some(ctrl) = CONTROLLER.get() {
            ctrl.stop_from_app();
        }
    }

    pub fn controller() -> Result<&'static Arc<CallController>, String> {
        CONTROLLER
            .get()
            .ok_or_else(|| "ios_call not initialized".to_owned())
    }
}

#[cfg(target_os = "ios")]
pub use ios_bridge::{init, is_call_active, shutdown};

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn call_start(config: CallLinkConfig) -> Result<CallSnapshot, String> {
    // Claim first: a CallKit failure can report `ended` before `start` returns.
    crate::ios_live_activity::claim_call(&config.session_id);
    let started = ios_bridge::controller().and_then(|ctrl| ctrl.start(config));
    if started.is_err() {
        crate::ios_live_activity::release_call(true);
    }
    started
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn call_stop() -> Result<(), String> {
    if let Ok(ctrl) = ios_bridge::controller() {
        ctrl.stop_from_app();
    }
    crate::ios_live_activity::release_call(true);
    Ok(())
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn call_mute(muted: bool) -> Result<(), String> {
    if let Ok(ctrl) = ios_bridge::controller() {
        ctrl.set_muted(muted);
    }
    Ok(())
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn call_status() -> CallSnapshot {
    ios_bridge::controller()
        .map(|c| c.status())
        .unwrap_or_default()
}

impl CallSessionHandle {
    /// Enqueue one captured audio frame without blocking the audio callback thread.
    pub fn push_audio(&self, frame: AudioFrame) -> bool {
        self.audio_tx.try_send(frame).is_ok()
    }

    /// Forward a headset / CallKit control to the session (248 Brief me).
    pub fn briefing_control(&self, control: BriefingControl) {
        let _ = self.control_tx.send(control);
    }

    /// Signal a network path change (`NWPathMonitor`): probes the active socket or
    /// immediately wakes a backoff sleep.
    pub fn notify_network_change(&self) {
        self.net_notify.notify_one();
    }

    /// Update muted flag reflected in [`Self::status`].
    pub fn set_muted(&self, muted: bool) {
        self.snapshot.lock().muted = muted;
    }

    /// Current snapshot for foreground UI re-sync.
    pub fn status(&self) -> CallSnapshot {
        self.snapshot.lock().clone()
    }

    /// Request graceful shutdown (`talk_stop` + close socket). Idempotent.
    pub fn stop(&self) {
        self.stop.cancel();
    }

    /// Whether shutdown has been requested or completed.
    pub fn is_stopped(&self) -> bool {
        self.stop.is_cancelled()
    }
}

/// Prepared [`CallSession`] ready to spawn on a Tokio runtime after CallKit starts.
struct PreparedSession {
    parsed: ParsedLink,
    timing: CallTiming,
    inputs: CallInputs,
    net_notify: Arc<Notify>,
    stop: CancellationToken,
    snapshot: Arc<Mutex<CallSnapshot>>,
    on_event: Arc<dyn Fn(CallEvent) + Send + Sync>,
}

/// What the call session receives from the device for the whole call (every connection of it).
struct CallInputs {
    /// Captured audio.
    audio_rx: mpsc::Receiver<AudioFrame>,
    /// 248: headset / AirPods / CallKit controls for a phone briefing.
    control_rx: mpsc::UnboundedReceiver<BriefingControl>,
    /// 248: whether CallKit mute paused the phone briefing, so unmute resumes only that pause. Lives for the
    /// call, not one connection: a mute made before a Wi-Fi → 5G reconnect still resumes on the unmute after it.
    paused_by_mute: bool,
}

impl PreparedSession {
    fn spawn_on(self, rt: &tokio::runtime::Handle) {
        rt.spawn(async move {
            run_session(
                self.parsed,
                self.timing,
                self.inputs,
                self.net_notify,
                self.stop,
                self.snapshot,
                self.on_event,
            )
            .await;
        });
    }
}

/// Native Noise-link call session driver.
pub struct CallSession;

impl CallSession {
    fn prepare(
        config: CallLinkConfig,
        timing: CallTiming,
        on_event: Arc<dyn Fn(CallEvent) + Send + Sync>,
    ) -> anyhow::Result<(CallSessionHandle, PreparedSession)> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let parsed = config.parse()?;
        let (audio_tx, audio_rx) = mpsc::channel(64);
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        let net_notify = Arc::new(Notify::new());
        let stop = CancellationToken::new();
        let snapshot = Arc::new(Mutex::new(CallSnapshot {
            active: true,
            talk_id: None,
            session_id: Some(parsed.session_id.clone()),
            engine_name: Some(parsed.engine_name.clone()),
            state: "idle".to_owned(),
            muted: false,
            reconnecting: false,
            agent_subtitle: String::new(),
            user_subtitle: String::new(),
        }));

        let handle = CallSessionHandle {
            audio_tx,
            control_tx,
            net_notify: net_notify.clone(),
            stop: stop.clone(),
            snapshot: snapshot.clone(),
        };
        let prepared = PreparedSession {
            parsed,
            timing,
            inputs: CallInputs {
                audio_rx,
                control_rx,
                paused_by_mute: false,
            },
            net_notify,
            stop,
            snapshot,
            on_event,
        };
        Ok((handle, prepared))
    }

    /// Start a new [`CallSession`] on the provided Tokio handle (or dedicated call runtime).
    pub fn start_on(
        rt: &tokio::runtime::Handle,
        config: CallLinkConfig,
        timing: CallTiming,
        on_event: Arc<dyn Fn(CallEvent) + Send + Sync>,
    ) -> anyhow::Result<CallSessionHandle> {
        let (handle, prepared) = Self::prepare(config, timing, on_event)?;
        prepared.spawn_on(rt);
        Ok(handle)
    }

    /// Start on the dedicated `theuth-ios-call` Tokio runtime (isolated from `ios_engine`).
    pub fn start(
        config: CallLinkConfig,
        on_event: Arc<dyn Fn(CallEvent) + Send + Sync>,
    ) -> anyhow::Result<CallSessionHandle> {
        Self::start_on(
            call_runtime().handle(),
            config,
            CallTiming::default(),
            on_event,
        )
    }
}

// ---------------------------------------------------------------------------
// Internal Noise + JSON-RPC transport & reconnect loop
// ---------------------------------------------------------------------------

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Deserialize)]
struct SessionHello {
    #[serde(default)]
    need_mldsa_pub: Option<bool>,
}

enum ConnectErr {
    Fatal(String),
    Transient(String),
}

enum PumpOutcome {
    Stopped,
    RemoteEnded(String),
    Disconnected(String),
}

struct EncryptedConn {
    ws: WsStream,
    transport: TransportState,
    asm: Reassembler,
    enc_buf: Vec<u8>,
    dec_buf: Vec<u8>,
    next_id: u64,
}

impl EncryptedConn {
    async fn send_json(&mut self, value: &serde_json::Value) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec(value)?;
        for rec in split(&bytes) {
            let n = self.transport.write_message(&rec, &mut self.enc_buf)?;
            self.ws
                .send(device_frame(OP_DATA, &self.enc_buf[..n]))
                .await?;
        }
        Ok(())
    }

    async fn call_rpc(
        &mut self,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
        ctx: &mut EventDispatch<'_>,
    ) -> Result<Result<serde_json::Value, (i64, String)>, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.send_json(&req)
            .await
            .map_err(|e| format!("send {method}: {e}"))?;

        let deadline = tokio::time::Instant::now() + timeout;
        tokio::time::timeout_at(deadline, async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Ping(p))) => {
                        let _ = self.ws.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Binary(b))) => {
                        let Some((op, payload)) = parse_device(&b) else {
                            continue;
                        };
                        match op {
                            OP_DATA => {
                                let n = self
                                    .transport
                                    .read_message(&payload, &mut self.dec_buf)
                                    .map_err(|e| format!("decrypt: {e}"))?;
                                let Some(msg) = self
                                    .asm
                                    .push(&self.dec_buf[..n])
                                    .map_err(|e| format!("reassemble: {e}"))?
                                else {
                                    continue;
                                };
                                let val: serde_json::Value = serde_json::from_slice(&msg)
                                    .map_err(|e| format!("json: {e}"))?;
                                if val.get("id").and_then(|v| v.as_u64()) == Some(id) {
                                    if let Some(err) = val.get("error") {
                                        let code =
                                            err.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
                                        let message = err
                                            .get("message")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("rpc error")
                                            .to_owned();
                                        return Ok(Err((code, message)));
                                    }
                                    return Ok(Ok(val
                                        .get("result")
                                        .cloned()
                                        .unwrap_or(serde_json::Value::Null)));
                                }
                                // Handle any subscription notifications that arrived before our reply.
                                let _ = ctx.handle_incoming(&val);
                            }
                            OP_CLOSE => return Err("relay closed connection".to_owned()),
                            OP_PRESENCE if payload.first() != Some(&1) => {
                                return Err("engine went offline".to_owned());
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                        return Err("websocket closed".to_owned());
                    }
                    Some(Ok(_)) => {}
                }
            }
        })
        .await
        .map_err(|_| format!("{method} timed out"))?
    }
}

async fn recv_device_frame(ws: &mut WsStream) -> Option<(u8, Bytes)> {
    loop {
        match ws.next().await? {
            Ok(Message::Ping(p)) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            Ok(Message::Binary(b)) => {
                if let Some(frame) = parse_device(&b) {
                    return Some(frame);
                }
            }
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

async fn recv_handshake_data(
    ws: &mut WsStream,
    deadline: tokio::time::Instant,
) -> Result<Bytes, ConnectErr> {
    tokio::time::timeout_at(deadline, async {
        loop {
            match recv_device_frame(ws).await {
                Some((OP_DATA, p)) => return Ok(p),
                Some((OP_CLOSE, r)) if r.first() == Some(&CLOSE_REFUSED) => {
                    return Err(ConnectErr::Fatal("refused".to_owned()));
                }
                Some((OP_CLOSE, r)) => {
                    return Err(ConnectErr::Transient(format!(
                        "relay closed (reason {:?})",
                        r.first()
                    )));
                }
                Some((OP_PRESENCE, p)) if p.first() != Some(&1) => {
                    return Err(ConnectErr::Transient("engine offline".to_owned()));
                }
                Some(_) => {}
                None => return Err(ConnectErr::Transient("relay closed socket".to_owned())),
            }
        }
    })
    .await
    .map_err(|_| ConnectErr::Transient("handshake timed out".to_owned()))?
}

async fn complete_v1_v2(
    ws: &mut WsStream,
    hs: HandshakeState,
    msg1: &[u8],
    timeout: Duration,
) -> Result<TransportState, ConnectErr> {
    let deadline = tokio::time::Instant::now() + timeout;
    ws.send(device_frame(OP_DATA, msg1))
        .await
        .map_err(|e| ConnectErr::Transient(format!("send msg1: {e}")))?;
    let msg2 = recv_handshake_data(ws, deadline).await?;
    let (transport, _) = initiator::finish(hs, &msg2)
        .map_err(|e| ConnectErr::Transient(format!("noise finish: {e}")))?;
    Ok(transport)
}

async fn complete_v3(
    ws: &mut WsStream,
    hs: HandshakeState,
    msg1: &[u8],
    identity: &Identity,
    pinned_mldsa_pub: &[u8; MLDSA65_PK_LEN],
    timeout: Duration,
) -> Result<TransportState, ConnectErr> {
    let deadline = tokio::time::Instant::now() + timeout;
    ws.send(device_frame(OP_DATA, msg1))
        .await
        .map_err(|e| ConnectErr::Transient(format!("send msg1: {e}")))?;
    let msg2 = recv_handshake_data(ws, deadline).await?;
    let (mut transport, hello_bytes, handshake_hash) = initiator::finish_with_hash(hs, &msg2)
        .map_err(|e| ConnectErr::Transient(format!("noise finish v3: {e}")))?;
    let engine_auth_ct = recv_handshake_data(ws, deadline).await?;
    initiator::verify_engine_auth_session(
        &mut transport,
        &engine_auth_ct,
        pinned_mldsa_pub,
        &handshake_hash,
    )
    .map_err(|e| ConnectErr::Fatal(format!("engine auth failed: {e}")))?;
    let hello: SessionHello = serde_json::from_slice(&hello_bytes)
        .map_err(|e| ConnectErr::Transient(format!("SessionHello: {e}")))?;
    let include_pk = hello.need_mldsa_pub == Some(true);
    let dev_auth_ct =
        initiator::write_device_auth(&mut transport, identity, &handshake_hash, include_pk)
            .map_err(|e| ConnectErr::Fatal(format!("device auth: {e}")))?;
    ws.send(device_frame(OP_DATA, &dev_auth_ct))
        .await
        .map_err(|e| ConnectErr::Transient(format!("send DeviceAuth: {e}")))?;
    Ok(transport)
}

async fn connect_encrypted(
    parsed: &ParsedLink,
    timing: CallTiming,
) -> Result<EncryptedConn, ConnectErr> {
    let url = format!("{}/h/{}", parsed.relay_url, b64(&parsed.engine_pub));
    let mut req = url
        .as_str()
        .into_client_request()
        .map_err(|e| ConnectErr::Fatal(format!("bad relay url: {e}")))?;
    req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        SUBPROTOCOLS
            .parse()
            .map_err(|e| ConnectErr::Fatal(format!("bad subprotocol: {e}")))?,
    );

    let (mut ws, _) =
        tokio::time::timeout(timing.dial_timeout, tokio_tungstenite::connect_async(req))
            .await
            .map_err(|_| ConnectErr::Transient("relay connect timed out".to_owned()))?
            .map_err(|e| ConnectErr::Transient(format!("relay connect failed: {e}")))?;

    // Wait for PRESENCE 1.
    let presence = tokio::time::timeout(timing.handshake_timeout, async {
        loop {
            match recv_device_frame(&mut ws).await {
                Some((OP_PRESENCE, p)) => return Ok(p.first() == Some(&1)),
                Some((OP_CLOSE, r)) if r.first() == Some(&CLOSE_REFUSED) => {
                    return Err(ConnectErr::Fatal("refused".to_owned()));
                }
                Some((OP_CLOSE, _)) | None => {
                    return Err(ConnectErr::Transient(
                        "relay closed before presence".to_owned(),
                    ));
                }
                Some(_) => {}
            }
        }
    })
    .await
    .map_err(|_| ConnectErr::Transient("presence timed out".to_owned()))??;

    if !presence {
        return Err(ConnectErr::Transient("engine offline".to_owned()));
    }

    let transport = match (
        parsed.engine_mlkem_pub.as_ref(),
        parsed.engine_mldsa_pub.as_ref(),
    ) {
        (Some(kem), Some(dsa)) => {
            let (hs, msg1) =
                initiator::session_v3(&parsed.identity, &parsed.engine_pub, kem, dsa, 0)
                    .map_err(|e| ConnectErr::Fatal(format!("session_v3: {e}")))?;
            complete_v3(
                &mut ws,
                hs,
                &msg1,
                &parsed.identity,
                dsa,
                timing.handshake_timeout,
            )
            .await?
        }
        (None, Some(_)) => {
            return Err(ConnectErr::Fatal(
                "mldsa_pub pinned without mlkem_pub".to_owned(),
            ));
        }
        (Some(kem), None) => {
            let (hs, msg1) = initiator::session_v2(&parsed.identity, &parsed.engine_pub, kem, 0)
                .map_err(|e| ConnectErr::Fatal(format!("session_v2: {e}")))?;
            complete_v1_v2(&mut ws, hs, &msg1, timing.handshake_timeout).await?
        }
        (None, None) => {
            let (hs, msg1) = initiator::session(&parsed.identity, &parsed.engine_pub, 0)
                .map_err(|e| ConnectErr::Fatal(format!("session: {e}")))?;
            complete_v1_v2(&mut ws, hs, &msg1, timing.handshake_timeout).await?
        }
    };

    Ok(EncryptedConn {
        ws,
        transport,
        asm: Reassembler::default(),
        enc_buf: vec![0u8; MAX_MSG],
        dec_buf: vec![0u8; MAX_MSG],
        next_id: 1,
    })
}

struct EventDispatch<'a> {
    session_id: &'a str,
    talk_id: Option<String>,
    snapshot: &'a Arc<Mutex<CallSnapshot>>,
    on_event: &'a Arc<dyn Fn(CallEvent) + Send + Sync>,
}

impl EventDispatch<'_> {
    /// Inspect an incoming JSON-RPC message; returns `Some(reason)` if our talk finished.
    fn handle_incoming(&mut self, val: &serde_json::Value) -> Option<String> {
        let method = val.get("method").and_then(|v| v.as_str())?;
        if method != "subscribe_topics" && method != "subscribe_events" {
            return None;
        }
        let result = val.get("params")?.get("result")?;
        let (topic, event) = if let (Some(t), Some(ev)) = (
            result.get("topic").and_then(|v| v.as_str()),
            result.get("event"),
        ) {
            (Some(t), ev)
        } else {
            (None, result)
        };
        let ev_type = event.get("type").and_then(|v| v.as_str())?;

        // Voice events (SpeechStarted / SpeechAudio / SpeechFinished).
        if topic == Some("voice.events")
            || matches!(ev_type, "SpeechStarted" | "SpeechAudio" | "SpeechFinished")
        {
            let ev_session = event.get("session").and_then(|v| v.as_str()).unwrap_or("");
            if !ev_session.is_empty() && ev_session != self.session_id {
                return None;
            }
            match ev_type {
                "SpeechStarted" => {
                    let id = event.get("id")?.as_str()?.to_owned();
                    let sink = event
                        .get("sink")
                        .and_then(|v| v.as_str())
                        .unwrap_or("client")
                        .to_owned();
                    if sink == "client" {
                        (self.on_event)(CallEvent::SpeechStarted {
                            id,
                            session: ev_session.to_owned(),
                            sink,
                        });
                    }
                }
                "SpeechAudio" => {
                    let id = event.get("id")?.as_str()?.to_owned();
                    let seq = event.get("seq")?.as_u64()? as u32;
                    let opus = event.get("opus")?.as_str()?.to_owned();
                    (self.on_event)(CallEvent::SpeechAudio {
                        id,
                        session: ev_session.to_owned(),
                        seq,
                        opus,
                    });
                }
                "SpeechFinished" => {
                    let id = event.get("id")?.as_str()?.to_owned();
                    let sink = event
                        .get("sink")
                        .and_then(|v| v.as_str())
                        .unwrap_or("client")
                        .to_owned();
                    let reason = event
                        .get("reason")
                        .cloned()
                        .unwrap_or(serde_json::json!({"reason": "done"}));
                    (self.on_event)(CallEvent::SpeechFinished {
                        id,
                        session: ev_session.to_owned(),
                        reason,
                        sink,
                    });
                }
                _ => {}
            }
            return None;
        }

        // Talk events.
        if topic == Some("talk.events")
            || matches!(
                ev_type,
                "TalkStarted"
                    | "TalkState"
                    | "TalkLevel"
                    | "Heard"
                    | "Saying"
                    | "Submitted"
                    | "Holding"
                    | "Resumed"
                    | "Interrupted"
                    | "Flush"
                    | "Degraded"
                    | "TalkFinished"
                    | "Announced"
            )
        {
            let ev_id = event.get("id").and_then(|v| v.as_str());
            if let (Some(mine), Some(got)) = (self.talk_id.as_deref(), ev_id)
                && mine != got
            {
                return None;
            }
            {
                let mut snap = self.snapshot.lock();
                match ev_type {
                    "TalkStarted" => {
                        snap.state = "listening".to_owned();
                    }
                    "TalkState" => {
                        if let Some(st) = event.get("state").and_then(|v| v.as_str()) {
                            snap.state = st.to_owned();
                            if st == "thinking" {
                                snap.agent_subtitle.clear();
                            }
                        }
                    }
                    "Saying" => {
                        if let Some(t) = event.get("text").and_then(|v| v.as_str()) {
                            snap.agent_subtitle = t.to_owned();
                        }
                    }
                    "Heard" => {
                        if let Some(t) = event.get("text").and_then(|v| v.as_str()) {
                            snap.user_subtitle = t.to_owned();
                        }
                    }
                    "Submitted" => {
                        snap.user_subtitle.clear();
                    }
                    "TalkFinished" => {
                        snap.active = false;
                        snap.state = "idle".to_owned();
                    }
                    _ => {}
                }
            }
            (self.on_event)(CallEvent::TalkEvent {
                event: event.clone(),
            });
            if ev_type == "TalkFinished" {
                let reason = event
                    .get("reason")
                    .and_then(|r| r.get("reason"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("stopped")
                    .to_owned();
                return Some(reason);
            }
        }
        None
    }
}

async fn subscribe_talk_events(
    conn: &mut EncryptedConn,
    session_id: &str,
    timeout: Duration,
    ctx: &mut EventDispatch<'_>,
) -> Result<(), String> {
    let topics = serde_json::json!([["talk.events", "voice.events"], session_id, false]);
    match conn
        .call_rpc("subscribe_topics", topics, timeout, ctx)
        .await?
    {
        Ok(_) => Ok(()),
        Err((-32601, _)) => {
            // Fallback for older engines without `subscribe_topics`.
            let params = serde_json::json!([session_id, false]);
            conn.call_rpc("subscribe_events", params, timeout, ctx)
                .await?
                .map(|_| ())
                .map_err(|(_, msg)| format!("subscribe_events: {msg}"))
        }
        Err((_, msg)) => Err(format!("subscribe_topics: {msg}")),
    }
}

async fn pump_connection(
    mut conn: EncryptedConn,
    talk_id: &str,
    timing: CallTiming,
    inputs: &mut CallInputs,
    net_notify: &Arc<Notify>,
    stop: &CancellationToken,
    ctx: &mut EventDispatch<'_>,
) -> PumpOutcome {
    let mut ping_interval = tokio::time::interval(timing.ping_interval);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip immediate first tick.
    ping_interval.tick().await;

    let mut pong_deadline: Option<tokio::time::Instant> = None;
    let mut logged_first_audio = false;

    loop {
        let pong_sleep = async {
            match pong_deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            _ = stop.cancelled() => {
                // Hanging up pauses a briefing riding this talk (248 §5.6); a no-op without one.
                let _ = conn
                    .call_rpc(
                        "talk_set_responder",
                        serde_json::json!([talk_id, null]),
                        Duration::from_secs(2),
                        ctx,
                    )
                    .await;
                // Best-effort `talk_stop` so the engine immediately frees the talk slot.
                let _ = conn
                    .call_rpc(
                        "talk_stop",
                        serde_json::json!([talk_id]),
                        Duration::from_secs(2),
                        ctx,
                    )
                    .await;
                let _ = conn.ws.close(None).await;
                return PumpOutcome::Stopped;
            }
            Some(control) = inputs.control_rx.recv() => {
                if let Err(e) = apply_briefing_control(&mut conn, talk_id, control, &mut inputs.paused_by_mute, ctx).await {
                    return PumpOutcome::Disconnected(e);
                }
            }
            Some(frame) = inputs.audio_rx.recv() => {
                let id = conn.next_id;
                conn.next_id += 1;
                if !logged_first_audio {
                    logged_first_audio = true;
                    tracing::info!(
                        %talk_id,
                        bytes = frame.pcm_i16_le.len(),
                        "ios_call: sending first captured talk_audio chunk"
                    );
                }
                let pcm_b64 = STANDARD.encode(&frame.pcm_i16_le);
                let req = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "talk_audio",
                    "params": [talk_id, pcm_b64, frame.played_seq, frame.played_speech],
                });
                if let Err(e) = conn.send_json(&req).await {
                    return PumpOutcome::Disconnected(format!("send talk_audio: {e}"));
                }
            }
            _ = net_notify.notified() => {
                // NWPathMonitor signaled a network transition: probe socket liveness immediately.
                if conn.ws.send(Message::Ping(b"net-probe".to_vec().into())).await.is_err() {
                    return PumpOutcome::Disconnected("network change probe failed".to_owned());
                }
                if pong_deadline.is_none() {
                    pong_deadline = Some(tokio::time::Instant::now() + timing.pong_timeout);
                }
            }
            _ = ping_interval.tick() => {
                if conn.ws.send(Message::Ping(b"keepalive".to_vec().into())).await.is_err() {
                    return PumpOutcome::Disconnected("keepalive ping failed".to_owned());
                }
                if pong_deadline.is_none() {
                    pong_deadline = Some(tokio::time::Instant::now() + timing.pong_timeout);
                }
            }
            _ = pong_sleep => {
                let _ = conn.ws.close(None).await;
                return PumpOutcome::Disconnected("pong timeout".to_owned());
            }
            frame = conn.ws.next() => match frame {
                Some(Ok(Message::Ping(p))) => {
                    if conn.ws.send(Message::Pong(p)).await.is_err() {
                        return PumpOutcome::Disconnected("pong send failed".to_owned());
                    }
                }
                Some(Ok(Message::Pong(_))) => {
                    pong_deadline = None;
                }
                Some(Ok(Message::Binary(b))) => {
                    let Some((op, payload)) = parse_device(&b) else {
                        continue;
                    };
                    match op {
                        OP_DATA => {
                            let Ok(n) = conn.transport.read_message(&payload, &mut conn.dec_buf) else {
                                return PumpOutcome::Disconnected("noise decrypt failed".to_owned());
                            };
                            let Ok(maybe) = conn.asm.push(&conn.dec_buf[..n]) else {
                                return PumpOutcome::Disconnected("record reassembly failed".to_owned());
                            };
                            if let Some(msg) = maybe
                                && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&msg)
                            {
                                if let Some(err) = val.get("error") {
                                    tracing::warn!(%talk_id, error = %err, "ios_call: JSON-RPC error during call");
                                }
                                if let Some(reason) = ctx.handle_incoming(&val) {
                                    let _ = conn.ws.close(None).await;
                                    return PumpOutcome::RemoteEnded(reason);
                                }
                            }
                        }
                        OP_CLOSE => {
                            return PumpOutcome::Disconnected("relay closed session".to_owned());
                        }
                        OP_PRESENCE if payload.first() != Some(&1) => {
                            return PumpOutcome::Disconnected("engine went offline".to_owned());
                        }
                        _ => {}
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                    return PumpOutcome::Disconnected("websocket closed".to_owned());
                }
                Some(Ok(_)) => {}
            }
        }
    }
}

/// 248 Brief me: map a headset / CallKit control onto the phone briefing (if one runs or is paused) and perform
/// it over this connection. `Err` only on a transport failure; RPC errors (old engine, no briefing) are logged.
async fn apply_briefing_control(
    conn: &mut EncryptedConn,
    talk_id: &str,
    control: BriefingControl,
    paused_by_mute: &mut bool,
    ctx: &mut EventDispatch<'_>,
) -> Result<(), String> {
    let timeout = Duration::from_secs(4);
    let state = match conn
        .call_rpc("briefing_state", serde_json::json!([null]), timeout, ctx)
        .await?
    {
        Ok(state) => state,
        Err((_, msg)) => {
            tracing::debug!(%talk_id, "ios_call: briefing_state: {msg}");
            return Ok(());
        }
    };
    let Some((id, status)) = phone_briefing(&state) else {
        return Ok(());
    };
    let Some(mv) = briefing_move(control, &status, *paused_by_mute) else {
        return Ok(());
    };
    tracing::info!(%talk_id, briefing = %id, ?control, ?mv, "ios_call: headset control");
    *paused_by_mute = mv == BriefingMove::Pause && control == BriefingControl::Muted(true);
    for (method, params) in briefing_calls(mv, talk_id, &id) {
        if let Err((_, msg)) = conn.call_rpc(method, params, timeout, ctx).await? {
            tracing::warn!(%talk_id, briefing = %id, "ios_call: {method}: {msg}");
            break;
        }
    }
    Ok(())
}

/// Build JSON-RPC positional parameters for `talk_start`.
///
/// When `open_with` is `None`, emits the exact legacy 3-element array `[session, "client", rate]`
/// so existing calling behavior and older engines are 100% unaffected.
pub(crate) fn build_talk_start_params(
    session_id: &str,
    sample_rate: u32,
    open_with: Option<&TalkOpenWith>,
) -> serde_json::Value {
    match open_with {
        Some(ow) => serde_json::json!([session_id, "client", sample_rate, ow]),
        None => serde_json::json!([session_id, "client", sample_rate]),
    }
}

async fn run_session(
    parsed: ParsedLink,
    timing: CallTiming,
    mut inputs: CallInputs,
    net_notify: Arc<Notify>,
    stop: CancellationToken,
    snapshot: Arc<Mutex<CallSnapshot>>,
    on_event: Arc<dyn Fn(CallEvent) + Send + Sync>,
) {
    let mut ctx = EventDispatch {
        session_id: &parsed.session_id,
        talk_id: None,
        snapshot: &snapshot,
        on_event: &on_event,
    };

    // 1. Initial connection + subscribe + `talk_start`.
    let mut conn = match tokio::select! {
        _ = stop.cancelled() => {
            finish_session(&snapshot, &on_event, "stopped");
            return;
        }
        res = connect_encrypted(&parsed, timing) => res,
    } {
        Ok(c) => c,
        Err(ConnectErr::Fatal(e) | ConnectErr::Transient(e)) => {
            tracing::warn!(error = %e, "ios_call: initial connect failed");
            finish_session(&snapshot, &on_event, &e);
            return;
        }
    };

    if let Err(e) = subscribe_talk_events(
        &mut conn,
        &parsed.session_id,
        timing.handshake_timeout,
        &mut ctx,
    )
    .await
    {
        tracing::warn!(error = %e, "ios_call: subscribe failed");
        let _ = conn.ws.close(None).await;
        finish_session(&snapshot, &on_event, &e);
        return;
    }

    let talk_start_params = build_talk_start_params(
        &parsed.session_id,
        parsed.sample_rate,
        parsed.open_with.as_ref(),
    );
    let talk_id = match conn
        .call_rpc(
            "talk_start",
            talk_start_params,
            timing.handshake_timeout,
            &mut ctx,
        )
        .await
    {
        Ok(Ok(val)) => match val.as_str() {
            Some(tid) => tid.to_owned(),
            None => {
                let _ = conn.ws.close(None).await;
                finish_session(&snapshot, &on_event, "talk_start returned invalid id");
                return;
            }
        },
        Ok(Err((_, msg))) => {
            let _ = conn.ws.close(None).await;
            finish_session(&snapshot, &on_event, &msg);
            return;
        }
        Err(e) => {
            let _ = conn.ws.close(None).await;
            finish_session(&snapshot, &on_event, &e);
            return;
        }
    };

    ctx.talk_id = Some(talk_id.clone());
    {
        let mut snap = snapshot.lock();
        snap.active = true;
        snap.talk_id = Some(talk_id.clone());
        snap.state = "listening".to_owned();
        snap.reconnecting = false;
    }
    (on_event)(CallEvent::Connected {
        talk_id: talk_id.clone(),
        session_id: parsed.session_id.clone(),
        state: "listening".to_owned(),
    });

    // 2. Active pump + automatic reconnect/reattach loop on transient drops.
    let mut current_conn = Some(conn);
    loop {
        if let Some(c) = current_conn.take() {
            match pump_connection(
                c,
                &talk_id,
                timing,
                &mut inputs,
                &net_notify,
                &stop,
                &mut ctx,
            )
            .await
            {
                PumpOutcome::Stopped => {
                    finish_session(&snapshot, &on_event, "stopped");
                    return;
                }
                PumpOutcome::RemoteEnded(reason) => {
                    finish_session(&snapshot, &on_event, &reason);
                    return;
                }
                PumpOutcome::Disconnected(why) => {
                    tracing::info!(%talk_id, reason = %why, "ios_call: link dropped; attempting talk_reattach");
                }
            }
        }

        // Reconnect within `timing.reconnect_budget` (matches engine's 15 s grace).
        snapshot.lock().reconnecting = true;
        let dropped_at = Instant::now();
        let mut backoff = timing.initial_backoff;
        let mut attempt: u32 = 0;

        let reattached = loop {
            if stop.is_cancelled() {
                finish_session(&snapshot, &on_event, "stopped");
                return;
            }
            if dropped_at.elapsed() >= timing.reconnect_budget {
                finish_session(&snapshot, &on_event, "disconnected");
                return;
            }
            attempt += 1;
            (on_event)(CallEvent::Reconnecting { attempt });

            if attempt > 1 {
                tokio::select! {
                    _ = stop.cancelled() => {
                        finish_session(&snapshot, &on_event, "stopped");
                        return;
                    }
                    _ = net_notify.notified() => {}
                    _ = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(timing.max_backoff);
            }

            let mut next_conn = match tokio::select! {
                _ = stop.cancelled() => {
                    finish_session(&snapshot, &on_event, "stopped");
                    return;
                }
                res = connect_encrypted(&parsed, timing) => res,
            } {
                Ok(c) => c,
                Err(ConnectErr::Fatal(e)) => {
                    finish_session(&snapshot, &on_event, &e);
                    return;
                }
                Err(ConnectErr::Transient(e)) => {
                    tracing::debug!(attempt, error = %e, "ios_call: reconnect attempt failed");
                    continue;
                }
            };

            if let Err(e) = subscribe_talk_events(
                &mut next_conn,
                &parsed.session_id,
                timing.handshake_timeout,
                &mut ctx,
            )
            .await
            {
                tracing::debug!(attempt, error = %e, "ios_call: resubscribe failed");
                let _ = next_conn.ws.close(None).await;
                continue;
            }

            match next_conn
                .call_rpc(
                    "talk_reattach",
                    serde_json::json!([talk_id]),
                    timing.handshake_timeout,
                    &mut ctx,
                )
                .await
            {
                Ok(Ok(active)) => {
                    let state = active
                        .get("state")
                        .and_then(|v| v.as_str())
                        .unwrap_or("listening")
                        .to_owned();
                    {
                        let mut snap = snapshot.lock();
                        snap.reconnecting = false;
                        snap.state = state.clone();
                    }
                    (on_event)(CallEvent::Reattached {
                        talk_id: talk_id.clone(),
                        state,
                    });
                    break next_conn;
                }
                Ok(Err((_, msg))) => {
                    tracing::info!(%talk_id, error = %msg, "ios_call: talk_reattach rejected by engine");
                    let _ = next_conn.ws.close(None).await;
                    finish_session(&snapshot, &on_event, &msg);
                    return;
                }
                Err(e) => {
                    tracing::debug!(attempt, error = %e, "ios_call: talk_reattach transport error");
                    let _ = next_conn.ws.close(None).await;
                    continue;
                }
            }
        };

        current_conn = Some(reattached);
    }
}

fn finish_session(
    snapshot: &Arc<Mutex<CallSnapshot>>,
    on_event: &Arc<dyn Fn(CallEvent) + Send + Sync>,
    reason: &str,
) {
    {
        let mut snap = snapshot.lock();
        snap.active = false;
        snap.reconnecting = false;
        snap.state = "idle".to_owned();
    }
    (on_event)(CallEvent::Ended {
        reason: reason.to_owned(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use link::conn::{Handshake, respond_with_policy};
    use link::identity::{MlDsaIdentity, MlKemIdentity};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use tokio::net::TcpListener;

    type RecordedAudioFrame = (Vec<u8>, Option<u32>, Option<String>);

    /// In-process mock relay + Noise responder + Talk RPC engine for integration tests.
    struct MockEngine {
        relay_url: String,
        engine_id: String,
        engine_mlkem_pub: String,
        engine_mldsa_pub: String,
        connections: Arc<AtomicU32>,
        reattach_calls: Arc<AtomicU32>,
        audio_frames: Arc<Mutex<Vec<RecordedAudioFrame>>>,
        talk_start_params: Arc<Mutex<Vec<Vec<serde_json::Value>>>>,
        /// 248: every other method (briefing_*, talk_set_responder) with its params, in arrival order.
        other_calls: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
        /// 248: the status `briefing_state` reports for the phone briefing `brf_1` (default `paused`).
        briefing_status: Arc<Mutex<&'static str>>,
        pong_received: Arc<AtomicBool>,
        stop_received: Arc<AtomicBool>,
        drop_first_conn: Arc<Notify>,
        expire_on_drop: Arc<AtomicBool>,
        shutdown: CancellationToken,
    }

    impl MockEngine {
        async fn spawn(device_pub: [u8; 32], use_v3: bool) -> Self {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let mut priv_key = [0u8; 32];
            rand::fill(&mut priv_key);
            let mut engine_identity = Identity::from_private(priv_key);
            if use_v3 {
                engine_identity.mlkem = Some(MlKemIdentity::generate());
                engine_identity.mldsa = Some(MlDsaIdentity::generate());
            }
            let engine_id = engine_identity.id.clone();
            let engine_mlkem_pub = engine_identity
                .mlkem
                .as_ref()
                .map(|k| b64(&k.public))
                .unwrap_or_default();
            let engine_mldsa_pub = engine_identity
                .mldsa
                .as_ref()
                .map(|d| b64(&d.public))
                .unwrap_or_default();

            let connections = Arc::new(AtomicU32::new(0));
            let reattach_calls = Arc::new(AtomicU32::new(0));
            let audio_frames = Arc::new(Mutex::new(Vec::new()));
            let talk_start_params = Arc::new(Mutex::new(Vec::new()));
            let other_calls: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
                Arc::new(Mutex::new(Vec::new()));
            let briefing_status = Arc::new(Mutex::new("paused"));
            let pong_received = Arc::new(AtomicBool::new(false));
            let stop_received = Arc::new(AtomicBool::new(false));
            let drop_first_conn = Arc::new(Notify::new());
            let expire_on_drop = Arc::new(AtomicBool::new(false));
            let shutdown = CancellationToken::new();

            let active_talk_id: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));

            let s_conns = connections.clone();
            let s_reattach = reattach_calls.clone();
            let s_audio = audio_frames.clone();
            let s_talk_start_params = talk_start_params.clone();
            let s_other = other_calls.clone();
            let s_pong = pong_received.clone();
            let s_stop = stop_received.clone();
            let s_drop = drop_first_conn.clone();
            let s_expire = expire_on_drop.clone();
            let s_shutdown = shutdown.clone();
            let s_talk = active_talk_id.clone();
            let s_briefing_status = briefing_status.clone();

            tokio::spawn(async move {
                loop {
                    let accept = tokio::select! {
                        _ = s_shutdown.cancelled() => break,
                        res = listener.accept() => match res {
                            Ok((stream, _)) => stream,
                            Err(_) => break,
                        }
                    };
                    let conn_num = s_conns.fetch_add(1, Ordering::SeqCst) + 1;
                    let eng_id = engine_identity.clone();
                    let reattach = s_reattach.clone();
                    let audio = s_audio.clone();
                    let talk_start_params = s_talk_start_params.clone();
                    let other_calls = s_other.clone();
                    let pong = s_pong.clone();
                    let stop = s_stop.clone();
                    let drop_notify = s_drop.clone();
                    let expire = s_expire.clone();
                    let talk_slot = s_talk.clone();
                    let briefing_status = s_briefing_status.clone();

                    tokio::spawn(async move {
                        #[allow(clippy::result_large_err)]
                        let accept_cb =
                            |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                resp.headers_mut().insert(
                                    "Sec-WebSocket-Protocol",
                                    tokio_tungstenite::tungstenite::http::HeaderValue::from_static(
                                        "theuth-link-3",
                                    ),
                                );
                                Ok(resp)
                            };
                        let Ok(mut ws) =
                            tokio_tungstenite::accept_hdr_async(accept, accept_cb).await
                        else {
                            return;
                        };
                        if ws.send(device_frame(OP_PRESENCE, &[1])).await.is_err() {
                            return;
                        }
                        let msg1 = loop {
                            match ws.next().await {
                                Some(Ok(Message::Binary(b))) => {
                                    if let Some((OP_DATA, p)) = parse_device(&b) {
                                        break p;
                                    }
                                }
                                _ => return,
                            }
                        };
                        let Some(Handshake::Session {
                            mut transport,
                            msg2,
                            v3,
                            handshake_hash,
                            ..
                        }) = respond_with_policy(
                            &msg1,
                            &eng_id,
                            "mock-mac",
                            |k| {
                                (*k == device_pub).then_some(link::conn::DeviceAuthPolicy {
                                    v2_confirmed: false,
                                    v3_confirmed: false,
                                    has_mldsa_pub: false,
                                })
                            },
                            |_| None,
                        )
                        else {
                            return;
                        };
                        if ws.send(device_frame(OP_DATA, &msg2)).await.is_err() {
                            return;
                        }
                        if v3 {
                            let h = handshake_hash.unwrap();
                            let mldsa = eng_id.mldsa.as_ref().unwrap();
                            let sig = mldsa.sign_tagged(link::identity::ENGINE_AUTH_TAG_V3, &h);
                            let auth_pt = link::identity::encode_auth_frame(None, &sig);
                            let mut buf = vec![0u8; MAX_MSG];
                            let n = transport.write_message(&auth_pt, &mut buf).unwrap();
                            if ws.send(device_frame(OP_DATA, &buf[..n])).await.is_err() {
                                return;
                            }
                            let dev_auth = loop {
                                match ws.next().await {
                                    Some(Ok(Message::Binary(b))) => {
                                        if let Some((OP_DATA, p)) = parse_device(&b) {
                                            break p;
                                        }
                                    }
                                    _ => return,
                                }
                            };
                            let mut pt = vec![0u8; MAX_MSG];
                            let _ = transport.read_message(&dev_auth, &mut pt).unwrap();
                        }

                        let mut asm = Reassembler::default();
                        let mut enc_buf = vec![0u8; MAX_MSG];
                        let mut dec_buf = vec![0u8; MAX_MSG];
                        let mut sub_id: Option<u64> = None;

                        let send_json = |transport: &mut snow::TransportState,
                                         enc_buf: &mut [u8],
                                         val: &serde_json::Value|
                         -> Vec<Message> {
                            let text = serde_json::to_vec(val).unwrap();
                            split(&text)
                                .map(|rec| {
                                    let n = transport.write_message(&rec, enc_buf).unwrap();
                                    device_frame(OP_DATA, &enc_buf[..n])
                                })
                                .collect()
                        };

                        if conn_num == 1 {
                            let _ = ws.send(Message::Ping(b"relay-ping".to_vec().into())).await;
                        }

                        loop {
                            let frame = tokio::select! {
                                _ = drop_notify.notified(), if conn_num == 1 => {
                                    if expire.load(Ordering::SeqCst) {
                                        *talk_slot.lock() = None;
                                    }
                                    let _ = ws.close(None).await;
                                    break;
                                }
                                msg = ws.next() => match msg {
                                    Some(Ok(m)) => m,
                                    _ => break,
                                }
                            };

                            match frame {
                                Message::Pong(p) if p.as_ref() == b"relay-ping" => {
                                    pong.store(true, Ordering::SeqCst);
                                }
                                Message::Ping(p) => {
                                    let _ = ws.send(Message::Pong(p)).await;
                                }
                                Message::Binary(b) => {
                                    let Some((OP_DATA, payload)) = parse_device(&b) else {
                                        continue;
                                    };
                                    let Ok(n) = transport.read_message(&payload, &mut dec_buf)
                                    else {
                                        break;
                                    };
                                    let Ok(Some(msg_bytes)) = asm.push(&dec_buf[..n]) else {
                                        continue;
                                    };
                                    let req: serde_json::Value =
                                        serde_json::from_slice(&msg_bytes).unwrap();
                                    let rpc_id = req["id"].clone();
                                    let method = req["method"].as_str().unwrap_or("");
                                    let params =
                                        req["params"].as_array().cloned().unwrap_or_default();

                                    let mut replies: Vec<serde_json::Value> = Vec::new();
                                    match method {
                                        "subscribe_topics" => {
                                            sub_id = Some(42);
                                            replies.push(serde_json::json!({
                                                "jsonrpc": "2.0",
                                                "id": rpc_id,
                                                "result": 42
                                            }));
                                        }
                                        "talk_start" => {
                                            talk_start_params.lock().push(params.clone());
                                            let session =
                                                params[0].as_str().unwrap_or("").to_owned();
                                            let tid = uuid::Uuid::now_v7().to_string();
                                            *talk_slot.lock() =
                                                Some((tid.clone(), session.clone()));
                                            replies.push(serde_json::json!({
                                                "jsonrpc": "2.0",
                                                "id": rpc_id,
                                                "result": tid
                                            }));
                                            if let Some(sid) = sub_id {
                                                replies.push(serde_json::json!({
                                                    "jsonrpc": "2.0",
                                                    "method": "subscribe_topics",
                                                    "params": {
                                                        "subscription": sid,
                                                        "result": {
                                                            "topic": "talk.events",
                                                            "version": 1,
                                                            "event": {
                                                                "type": "TalkStarted",
                                                                "id": tid,
                                                                "session": session,
                                                                "sink": "client",
                                                                "aec": "none",
                                                                "since_ms": 0
                                                            }
                                                        }
                                                    }
                                                }));
                                            }
                                        }
                                        "talk_reattach" => {
                                            reattach.fetch_add(1, Ordering::SeqCst);
                                            let want = params[0].as_str().unwrap_or("");
                                            let guard = talk_slot.lock().clone();
                                            if let Some((tid, session)) =
                                                guard.filter(|(t, _)| t == want)
                                            {
                                                replies.push(serde_json::json!({
                                                    "jsonrpc": "2.0",
                                                    "id": rpc_id,
                                                    "result": {
                                                        "id": tid,
                                                        "session": session,
                                                        "state": "listening",
                                                        "aec": "none"
                                                    }
                                                }));
                                            } else {
                                                replies.push(serde_json::json!({
                                                    "jsonrpc": "2.0",
                                                    "id": rpc_id,
                                                    "error": { "code": -32000, "message": "not talking" }
                                                }));
                                            }
                                        }
                                        "talk_audio" => {
                                            let pcm_b64 = params[1].as_str().unwrap_or("");
                                            let pcm = STANDARD.decode(pcm_b64).unwrap_or_default();
                                            let played_seq = params
                                                .get(2)
                                                .and_then(|v| v.as_u64())
                                                .map(|n| n as u32);
                                            let played_speech = params
                                                .get(3)
                                                .and_then(|v| v.as_str())
                                                .map(str::to_owned);
                                            let count = {
                                                let mut g = audio.lock();
                                                g.push((pcm, played_seq, played_speech));
                                                g.len()
                                            };
                                            replies.push(serde_json::json!({
                                                "jsonrpc": "2.0",
                                                "id": rpc_id,
                                                "result": null
                                            }));
                                            if let (Some(sid), Some((tid, session))) =
                                                (sub_id, talk_slot.lock().clone())
                                                && (count == 1 || count == 2)
                                            {
                                                let speech_id = format!("sp-{count}");
                                                replies.push(serde_json::json!({
                                                    "jsonrpc": "2.0",
                                                    "method": "subscribe_topics",
                                                    "params": {
                                                        "subscription": sid,
                                                        "result": {
                                                            "topic": "talk.events",
                                                            "version": 1,
                                                            "event": {
                                                                "type": "Heard",
                                                                "id": tid,
                                                                "utterance": count - 1,
                                                                "text": format!("User turn {count}"),
                                                                "final": true
                                                            }
                                                        }
                                                    }
                                                }));
                                                replies.push(serde_json::json!({
                                                    "jsonrpc": "2.0",
                                                    "method": "subscribe_topics",
                                                    "params": {
                                                        "subscription": sid,
                                                        "result": {
                                                            "topic": "talk.events",
                                                            "version": 1,
                                                            "event": {
                                                                "type": "Saying",
                                                                "id": tid,
                                                                "speech": speech_id,
                                                                "text": format!("Reply turn {count}.")
                                                            }
                                                        }
                                                    }
                                                }));
                                                replies.push(serde_json::json!({
                                                    "jsonrpc": "2.0",
                                                    "method": "subscribe_topics",
                                                    "params": {
                                                        "subscription": sid,
                                                        "result": {
                                                            "topic": "voice.events",
                                                            "version": 1,
                                                            "event": {
                                                                "type": "SpeechAudio",
                                                                "id": speech_id,
                                                                "session": session,
                                                                "seq": count - 1,
                                                                "opus": STANDARD.encode([1u8, 2, 3, 4])
                                                            }
                                                        }
                                                    }
                                                }));
                                            }
                                        }
                                        "talk_stop" => {
                                            stop.store(true, Ordering::SeqCst);
                                            let tid = params[0].as_str().unwrap_or("").to_owned();
                                            *talk_slot.lock() = None;
                                            replies.push(serde_json::json!({
                                                "jsonrpc": "2.0",
                                                "id": rpc_id,
                                                "result": null
                                            }));
                                            if let Some(sid) = sub_id {
                                                replies.push(serde_json::json!({
                                                    "jsonrpc": "2.0",
                                                    "method": "subscribe_topics",
                                                    "params": {
                                                        "subscription": sid,
                                                        "result": {
                                                            "topic": "talk.events",
                                                            "version": 1,
                                                            "event": {
                                                                "type": "TalkFinished",
                                                                "id": tid,
                                                                "reason": { "reason": "stopped" }
                                                            }
                                                        }
                                                    }
                                                }));
                                            }
                                        }
                                        other => {
                                            other_calls.lock().push((
                                                other.to_owned(),
                                                serde_json::Value::Array(params.clone()),
                                            ));
                                            // A phone briefing (paused unless the test says otherwise), so
                                            // headset controls have work to do.
                                            let result = if other == "briefing_state" {
                                                serde_json::json!({
                                                    "id": "brf_1",
                                                    "surface": "phone",
                                                    "status": *briefing_status.lock(),
                                                })
                                            } else {
                                                serde_json::Value::Null
                                            };
                                            replies.push(serde_json::json!({
                                                "jsonrpc": "2.0",
                                                "id": rpc_id,
                                                "result": result
                                            }));
                                        }
                                    }

                                    for r in replies {
                                        for m in send_json(&mut transport, &mut enc_buf, &r) {
                                            if ws.send(m).await.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                }
                                Message::Close(_) => break,
                                _ => {}
                            }
                        }
                    });
                }
            });

            Self {
                relay_url: format!("ws://{addr}"),
                engine_id,
                engine_mlkem_pub,
                engine_mldsa_pub,
                connections,
                reattach_calls,
                audio_frames,
                talk_start_params,
                other_calls,
                briefing_status,
                pong_received,
                stop_received,
                drop_first_conn,
                expire_on_drop,
                shutdown,
            }
        }
    }

    #[tokio::test]
    async fn call_session_streams_multi_turn_survives_drop_and_reattaches_v3() {
        let mut dev_priv = [0u8; 32];
        rand::fill(&mut dev_priv);
        let mlkem = MlKemIdentity::generate();
        let mldsa = MlDsaIdentity::generate();
        let dev_id = Identity::from_private_and_pq(dev_priv, mlkem.seed(), mldsa.seed());

        let mock = MockEngine::spawn(dev_id.public, true).await;
        let cfg = CallLinkConfig {
            relay_url: mock.relay_url.clone(),
            engine_id: mock.engine_id.clone(),
            engine_name: "mock-mac".into(),
            session_id: uuid::Uuid::now_v7().to_string(),
            sample_rate: 16_000,
            device_private_b64: b64(&dev_priv),
            device_mlkem_seed_b64: Some(b64(mlkem.seed())),
            device_mldsa_seed_b64: Some(b64(mldsa.seed())),
            engine_mlkem_pub_b64: Some(mock.engine_mlkem_pub.clone()),
            engine_mldsa_pub_b64: Some(mock.engine_mldsa_pub.clone()),
            cue_mode: CallCueMode::Full,
            cue_volume_db: 0.0,
            open_with: None,
        };

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = CallSession::start_on(
            &tokio::runtime::Handle::current(),
            cfg,
            CallTiming {
                initial_backoff: Duration::from_millis(20),
                max_backoff: Duration::from_millis(100),
                reconnect_budget: Duration::from_secs(5),
                ..CallTiming::default()
            },
            Arc::new(move |ev| {
                let _ = ev_tx.send(ev);
            }),
        )
        .unwrap();

        // 1. Wait for Connected.
        let talk_id = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match ev_rx.recv().await {
                    Some(CallEvent::Connected { talk_id, .. }) => break talk_id,
                    Some(CallEvent::Ended { reason }) => {
                        panic!("CallSession ended before connecting: {reason}");
                    }
                    Some(_) => {}
                    None => panic!("event channel closed before Connected"),
                }
            }
        })
        .await
        .expect("CallSession must connect and call talk_start");

        // 2. Push Turn 1 audio and expect SpeechAudio back + Ping/Pong answered.
        assert!(handle.push_audio(AudioFrame {
            pcm_i16_le: vec![0u8; 3200],
            played_seq: None,
            played_speech: None,
        }));
        let sp1 = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(CallEvent::SpeechAudio { id, seq, .. }) = ev_rx.recv().await {
                    break (id, seq);
                }
            }
        })
        .await
        .expect("must receive SpeechAudio on turn 1");
        assert_eq!(sp1, ("sp-1".to_owned(), 0));
        assert!(
            mock.pong_received.load(Ordering::SeqCst),
            "must answer relay RFC 6455 Ping with Pong"
        );

        // Snapshot tracks subtitles & mute for foreground visibilitychange re-sync.
        handle.set_muted(true);
        let snap1 = handle.status();
        assert!(snap1.active);
        assert!(snap1.muted);
        assert_eq!(snap1.talk_id.as_deref(), Some(talk_id.as_str()));
        assert_eq!(snap1.agent_subtitle, "Reply turn 1.");
        assert_eq!(snap1.user_subtitle, "User turn 1");

        // 3. Simulate mid-call socket drop (Wi-Fi -> 5G while locked).
        mock.drop_first_conn.notify_one();
        let reattached_tid = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(CallEvent::Reattached { talk_id, .. }) = ev_rx.recv().await {
                    break talk_id;
                }
            }
        })
        .await
        .expect("CallSession must reconnect and call talk_reattach after socket drop");
        assert_eq!(reattached_tid, talk_id);
        assert_eq!(mock.reattach_calls.load(Ordering::SeqCst), 1);
        assert_eq!(mock.connections.load(Ordering::SeqCst), 2);

        // 4. Push Turn 2 audio with played_seq/played_speech cursor from Turn 1.
        assert!(handle.push_audio(AudioFrame {
            pcm_i16_le: vec![1u8; 3200],
            played_seq: Some(0),
            played_speech: Some("sp-1".into()),
        }));
        let sp2 = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(CallEvent::SpeechAudio { id, seq, .. }) = ev_rx.recv().await {
                    break (id, seq);
                }
            }
        })
        .await
        .expect("must receive SpeechAudio on turn 2 after reattach");
        assert_eq!(sp2, ("sp-2".to_owned(), 1));

        {
            let frames = mock.audio_frames.lock();
            assert_eq!(frames.len(), 2);
            assert_eq!(frames[1].1, Some(0));
            assert_eq!(frames[1].2.as_deref(), Some("sp-1"));
        }

        // 5. Stop cleanly and verify talk_stop + Ended.
        handle.stop();
        let end_reason = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(CallEvent::Ended { reason }) = ev_rx.recv().await {
                    break reason;
                }
            }
        })
        .await
        .expect("CallSession must emit Ended on stop");
        assert_eq!(end_reason, "stopped");
        assert!(mock.stop_received.load(Ordering::SeqCst));
        assert!(!handle.status().active);

        mock.shutdown.cancel();
    }

    #[tokio::test]
    async fn call_session_ends_cleanly_when_reattach_rejected() {
        let mut dev_priv = [0u8; 32];
        rand::fill(&mut dev_priv);
        let dev_id = Identity::from_private(dev_priv);

        // Also exercises Noise link-1 handshake path.
        let mock = MockEngine::spawn(dev_id.public, false).await;
        mock.expire_on_drop.store(true, Ordering::SeqCst);

        let cfg = CallLinkConfig {
            relay_url: mock.relay_url.clone(),
            engine_id: mock.engine_id.clone(),
            engine_name: "mock-v1".into(),
            session_id: uuid::Uuid::now_v7().to_string(),
            sample_rate: 16_000,
            device_private_b64: b64(&dev_priv),
            device_mlkem_seed_b64: None,
            device_mldsa_seed_b64: None,
            engine_mlkem_pub_b64: None,
            engine_mldsa_pub_b64: None,
            cue_mode: CallCueMode::Full,
            cue_volume_db: 0.0,
            open_with: None,
        };

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = CallSession::start_on(
            &tokio::runtime::Handle::current(),
            cfg,
            CallTiming {
                initial_backoff: Duration::from_millis(20),
                max_backoff: Duration::from_millis(100),
                reconnect_budget: Duration::from_secs(5),
                ..CallTiming::default()
            },
            Arc::new(move |ev| {
                let _ = ev_tx.send(ev);
            }),
        )
        .unwrap();

        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match ev_rx.recv().await {
                    Some(CallEvent::Connected { .. }) => break,
                    Some(CallEvent::Ended { reason }) => {
                        panic!("CallSession v1 ended before connecting: {reason}");
                    }
                    Some(_) => {}
                    None => panic!("v1 event channel closed"),
                }
            }
        })
        .await
        .expect("connected");

        // Drop socket and expire the talk on engine: reattach returns "not talking".
        mock.drop_first_conn.notify_one();
        let reason = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(CallEvent::Ended { reason }) = ev_rx.recv().await {
                    break reason;
                }
            }
        })
        .await
        .expect("must end when engine rejects talk_reattach");
        assert!(reason.contains("not talking"), "got: {reason}");
        assert!(!handle.status().active);
        mock.shutdown.cancel();
    }

    #[tokio::test]
    async fn headset_next_skips_the_paused_phone_briefing_and_hang_up_detaches_it() {
        let mut dev_priv = [0u8; 32];
        rand::fill(&mut dev_priv);
        let dev_id = Identity::from_private(dev_priv);
        let mock = MockEngine::spawn(dev_id.public, false).await;
        let cfg = CallLinkConfig {
            relay_url: mock.relay_url.clone(),
            engine_id: mock.engine_id.clone(),
            engine_name: "mock-v1".into(),
            session_id: uuid::Uuid::now_v7().to_string(),
            sample_rate: 16_000,
            device_private_b64: b64(&dev_priv),
            device_mlkem_seed_b64: None,
            device_mldsa_seed_b64: None,
            engine_mlkem_pub_b64: None,
            engine_mldsa_pub_b64: None,
            cue_mode: CallCueMode::Full,
            cue_volume_db: 0.0,
            open_with: None,
        };
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = CallSession::start_on(
            &tokio::runtime::Handle::current(),
            cfg,
            CallTiming::default(),
            Arc::new(move |ev| {
                let _ = ev_tx.send(ev);
            }),
        )
        .unwrap();
        let talk_id = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match ev_rx.recv().await {
                    Some(CallEvent::Connected { talk_id, .. }) => break talk_id,
                    Some(CallEvent::Ended { reason }) => {
                        panic!("ended before connecting: {reason}")
                    }
                    Some(_) => {}
                    None => panic!("event channel closed"),
                }
            }
        })
        .await
        .expect("connected");

        let methods = |n: usize| {
            let other = mock.other_calls.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        let calls = other.lock().clone();
                        if calls.len() >= n {
                            break calls;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("briefing calls")
            }
        };

        // Unmuting never resumes a briefing that muting did not pause: only the state probe goes out.
        handle.briefing_control(BriefingControl::Muted(false));
        handle.briefing_control(BriefingControl::Next);
        let calls = methods(6).await;
        let names: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "briefing_state",
                "briefing_state",
                "talk_set_responder",
                "briefing_start",
                "briefing_answer",
                "talk_set_responder",
            ]
        );
        assert_eq!(calls[0].1, serde_json::json!([null]));
        assert_eq!(calls[3].1[0]["surface"], "phone");
        assert_eq!(calls[3].1[0]["resume"], true);
        assert_eq!(calls[4].1[0]["label"], "skip");
        assert_eq!(calls[4].1[0]["source"], "button");
        assert_eq!(
            calls[5].1,
            serde_json::json!([talk_id, { "kind": "briefing", "id": "brf_1" }])
        );

        // Hanging up hands the talk back first (pausing a running briefing), then stops it.
        handle.stop();
        let calls = methods(7).await;
        assert_eq!(calls[6].0, "talk_set_responder");
        assert_eq!(calls[6].1, serde_json::json!([talk_id, null]));
        mock.shutdown.cancel();
    }

    /// An AirPods press mutes the call and pauses the phone briefing; the link drops
    /// (Wi-Fi → 5G) and reattaches; the next press unmutes and resumes it — the reason for the pause
    /// outlives the connection it was made on.
    #[tokio::test]
    async fn a_mute_pause_resumes_on_unmute_after_a_reconnect() {
        let mut dev_priv = [0u8; 32];
        rand::fill(&mut dev_priv);
        let dev_id = Identity::from_private(dev_priv);
        let mock = MockEngine::spawn(dev_id.public, false).await;
        *mock.briefing_status.lock() = "running";
        let cfg = CallLinkConfig {
            relay_url: mock.relay_url.clone(),
            engine_id: mock.engine_id.clone(),
            engine_name: "mock-v1".into(),
            session_id: uuid::Uuid::now_v7().to_string(),
            sample_rate: 16_000,
            device_private_b64: b64(&dev_priv),
            device_mlkem_seed_b64: None,
            device_mldsa_seed_b64: None,
            engine_mlkem_pub_b64: None,
            engine_mldsa_pub_b64: None,
            cue_mode: CallCueMode::Full,
            cue_volume_db: 0.0,
            open_with: None,
        };
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let handle = CallSession::start_on(
            &tokio::runtime::Handle::current(),
            cfg,
            CallTiming {
                initial_backoff: Duration::from_millis(20),
                max_backoff: Duration::from_millis(100),
                reconnect_budget: Duration::from_secs(5),
                ..CallTiming::default()
            },
            Arc::new(move |ev| {
                let _ = ev_tx.send(ev);
            }),
        )
        .unwrap();
        let talk_id = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match ev_rx.recv().await {
                    Some(CallEvent::Connected { talk_id, .. }) => break talk_id,
                    Some(CallEvent::Ended { reason }) => {
                        panic!("ended before connecting: {reason}")
                    }
                    Some(_) => {}
                    None => panic!("event channel closed"),
                }
            }
        })
        .await
        .expect("connected");
        let methods = |n: usize| {
            let other = mock.other_calls.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        let calls = other.lock().clone();
                        if calls.len() >= n {
                            break calls;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("briefing calls")
            }
        };

        // Mute: the running phone briefing pauses (the talk lets go of it).
        handle.briefing_control(BriefingControl::Muted(true));
        let calls = methods(2).await;
        assert_eq!(
            calls[1],
            (
                "talk_set_responder".to_owned(),
                serde_json::json!([talk_id, null])
            )
        );
        *mock.briefing_status.lock() = "paused";

        // The link drops and the call reattaches on a new connection.
        mock.drop_first_conn.notify_one();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(CallEvent::Reattached { .. }) = ev_rx.recv().await {
                    break;
                }
            }
        })
        .await
        .expect("reattached");
        assert_eq!(mock.connections.load(Ordering::SeqCst), 2);

        // Unmute: the pause muting made resumes — briefing_start{resume} then re-attach.
        handle.briefing_control(BriefingControl::Muted(false));
        let calls = methods(5).await;
        let names: Vec<&str> = calls[2..].iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(
            names,
            vec!["briefing_state", "briefing_start", "talk_set_responder"]
        );
        assert_eq!(calls[3].1[0]["resume"], true);
        assert_eq!(
            calls[4].1,
            serde_json::json!([talk_id, { "kind": "briefing", "id": "brf_1" }])
        );
        handle.stop();
        mock.shutdown.cancel();
    }

    #[test]
    fn headset_controls_map_onto_the_briefing_status() {
        use BriefingControl as C;
        use BriefingMove as M;
        let cases = [
            (C::TogglePlayPause, "running", false, Some(M::Pause)),
            (
                C::TogglePlayPause,
                "awaiting_read_back",
                false,
                Some(M::Pause),
            ),
            (C::TogglePlayPause, "paused", false, Some(M::Resume)),
            (C::TogglePlayPause, "done", false, None),
            (C::Play, "paused", false, Some(M::Resume)),
            (C::Play, "running", false, None),
            (C::Pause, "running", false, Some(M::Pause)),
            (C::Pause, "paused", false, None),
            (C::Next, "running", false, Some(M::Skip)),
            (C::Next, "paused", false, Some(M::Skip)),
            (C::Next, "done", false, None),
            (C::Muted(true), "running", false, Some(M::Pause)),
            (C::Muted(false), "paused", true, Some(M::Resume)),
            (C::Muted(false), "paused", false, None),
        ];
        for (control, status, by_mute, want) in cases {
            assert_eq!(
                briefing_move(control, status, by_mute),
                want,
                "{control:?} on {status} (paused_by_mute={by_mute})"
            );
        }
        let desktop =
            serde_json::json!({ "id": "brf_1", "surface": "desktop", "status": "paused" });
        assert_eq!(phone_briefing(&desktop), None);
        assert_eq!(phone_briefing(&serde_json::Value::Null), None);
        let phone = serde_json::json!({ "id": "brf_2", "surface": "phone", "status": "running" });
        assert_eq!(
            phone_briefing(&phone),
            Some(("brf_2".to_owned(), "running".to_owned()))
        );
        let pause = briefing_calls(M::Pause, "t1", "brf_2");
        assert_eq!(
            pause,
            vec![("talk_set_responder", serde_json::json!(["t1", null]))]
        );
    }

    #[test]
    fn config_debug_redacts_secrets_and_rejects_bad_rate() {
        let cfg = CallLinkConfig {
            relay_url: "wss://relay.theuth.io".into(),
            engine_id: b64(&[7u8; 32]),
            engine_name: "mac".into(),
            session_id: "sess".into(),
            sample_rate: 12345,
            device_private_b64: "SUPER_SECRET_KEY".into(),
            device_mlkem_seed_b64: Some("SUPER_SECRET_KEM".into()),
            device_mldsa_seed_b64: Some("SUPER_SECRET_DSA".into()),
            engine_mlkem_pub_b64: None,
            engine_mldsa_pub_b64: None,
            cue_mode: CallCueMode::Full,
            cue_volume_db: 0.0,
            open_with: None,
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("SUPER_SECRET"));
        assert!(cfg.parse().is_err());
    }

    #[derive(Clone, Debug, PartialEq)]
    enum BridgeCueCall {
        Play {
            len: usize,
            gain: f32,
            looping: bool,
        },
        StopLoop {
            fade_ms: u32,
        },
        StopAll,
    }

    #[derive(Default)]
    struct MockBridge {
        started: Mutex<Vec<String>>,
        connected: AtomicU32,
        ended_app: AtomicU32,
        ended_remote: AtomicU32,
        muted: Mutex<Vec<bool>>,
        speech_starts: Mutex<Vec<String>>,
        speech_packets: Mutex<Vec<(String, u32, Vec<u8>)>>,
        speech_finishes: Mutex<Vec<(String, bool)>>,
        flushes: AtomicU32,
        cues: Mutex<Vec<BridgeCueCall>>,
    }

    impl CallAudioBridge for MockBridge {
        fn start_outgoing(&self, handle_name: &str) -> bool {
            self.started.lock().push(handle_name.to_owned());
            true
        }
        fn report_connected(&self) {
            self.connected.fetch_add(1, Ordering::SeqCst);
        }
        fn end_call(&self) {
            self.ended_app.fetch_add(1, Ordering::SeqCst);
        }
        fn end_call_remote(&self) {
            self.ended_remote.fetch_add(1, Ordering::SeqCst);
        }
        fn set_muted(&self, muted: bool) {
            self.muted.lock().push(muted);
        }
        fn speech_start(&self, id: &str) {
            self.speech_starts.lock().push(id.to_owned());
        }
        fn speech_audio(&self, id: &str, seq: u32, opus_bytes: &[u8]) {
            self.speech_packets
                .lock()
                .push((id.to_owned(), seq, opus_bytes.to_vec()));
        }
        fn speech_finish(&self, id: &str, ok: bool) {
            self.speech_finishes.lock().push((id.to_owned(), ok));
        }
        fn speech_flush(&self) {
            self.flushes.fetch_add(1, Ordering::SeqCst);
        }
        fn play_cue(&self, wav_bytes: &[u8], gain: f32, looping: bool) {
            self.cues.lock().push(BridgeCueCall::Play {
                len: wav_bytes.len(),
                gain,
                looping,
            });
        }
        fn stop_cue_loop(&self, fade_ms: u32) {
            self.cues.lock().push(BridgeCueCall::StopLoop { fade_ms });
        }
        fn stop_cues(&self) {
            self.cues.lock().push(BridgeCueCall::StopAll);
        }
    }

    #[tokio::test]
    async fn controller_wires_bidirectional_lifecycle_and_native_audio_directly() {
        let mut dev_priv = [0u8; 32];
        rand::fill(&mut dev_priv);
        let dev_id = Identity::from_private(dev_priv);
        let mock = MockEngine::spawn(dev_id.public, false).await;

        let bridge = Arc::new(MockBridge::default());
        let ui_events = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let ui_cap = ui_events.clone();
        let ctrl = CallController::new(
            bridge.clone(),
            Arc::new(move |_name, payload| {
                ui_cap.lock().push(payload);
            }),
        );

        let cfg = CallLinkConfig {
            relay_url: mock.relay_url.clone(),
            engine_id: mock.engine_id.clone(),
            engine_name: "Mac Studio".into(),
            session_id: uuid::Uuid::now_v7().to_string(),
            sample_rate: 16_000,
            device_private_b64: b64(&dev_priv),
            device_mlkem_seed_b64: None,
            device_mldsa_seed_b64: None,
            engine_mlkem_pub_b64: None,
            engine_mldsa_pub_b64: None,
            cue_mode: CallCueMode::Full,
            cue_volume_db: 0.0,
            open_with: None,
        };

        // 1. App starts call -> CallKit starts outgoing & reports connected once talk_start succeeds.
        ctrl.start_on(
            &tokio::runtime::Handle::current(),
            cfg.clone(),
            CallTiming::default(),
        )
        .expect("start_on must succeed");
        assert_eq!(bridge.started.lock().as_slice(), &["Mac Studio"]);

        tokio::time::timeout(Duration::from_secs(3), async {
            while bridge.connected.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("CallKit report_connected must be called on Connected");
        assert!(ctrl.is_active());

        // 1b. CallKit audio activation / deactivation callbacks MUST NOT end the call.
        ctrl.on_native_audio_activated();
        ctrl.on_native_audio_deactivated();
        ctrl.on_native_audio_activated();
        assert!(ctrl.is_active());
        assert_eq!(bridge.ended_app.load(Ordering::SeqCst), 0);
        assert_eq!(bridge.ended_remote.load(Ordering::SeqCst), 0);

        // 2. Native Swift audio arrives directly -> routed to engine -> SpeechAudio routed directly to Swift!
        ctrl.on_native_audio(vec![0u8; 3200], None, None);
        tokio::time::timeout(Duration::from_secs(3), async {
            while bridge.speech_packets.lock().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("SpeechAudio must flow directly to CallAudioBridge");
        assert_eq!(bridge.speech_packets.lock()[0].0, "sp-1");
        assert_eq!(bridge.speech_packets.lock()[0].2, vec![1u8, 2, 3, 4]);

        // 3. System CallKit End Call -> sends talk_stop to engine and ends session!
        ctrl.on_native_user_ended();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !mock.stop_received.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("System CallKit End Call must send talk_stop to engine");
        assert!(!ctrl.is_active());

        // 4. Second call ended from the app UI ("End talk") -> ends CallKit AND sends talk_stop!
        mock.stop_received.store(false, Ordering::SeqCst);
        ctrl.start_on(
            &tokio::runtime::Handle::current(),
            cfg,
            CallTiming::default(),
        )
        .expect("second start_on must succeed");
        tokio::time::timeout(Duration::from_secs(3), async {
            while bridge.connected.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("second call connected");

        ctrl.stop_from_app();
        assert_eq!(bridge.ended_app.load(Ordering::SeqCst), 1);
        tokio::time::timeout(Duration::from_secs(3), async {
            while !mock.stop_received.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("App stop_from_app must send talk_stop to engine");
        assert!(!ctrl.is_active());

        mock.shutdown.cancel();
    }

    #[test]
    fn bundled_set_c_wav_assets_are_48khz_mono_16bit_pcm_and_loop_is_gapless_wav() {
        let expected: &[(CueKind, usize)] = &[
            (CueKind::Listening, 5_760),     // 120 ms
            (CueKind::Sent, 4_800),          // 100 ms
            (CueKind::Thinking, 12_480),     // 260 ms
            (CueKind::ThinkingLoop, 72_000), // 1.500 s exact gapless WAV
            (CueKind::ThinkingTick, 24_000), // 500 ms thinned tick
            (CueKind::Done, 5_760),          // 120 ms
            (CueKind::Error, 10_560),        // 220 ms
            (CueKind::Ended, 6_720),         // 140 ms
        ];
        for &(kind, expected_samples) in expected {
            let wav = cue_wav_bytes(kind);
            assert!(wav.len() >= 44, "{kind:?} header missing");
            assert_eq!(&wav[0..4], b"RIFF", "{kind:?} RIFF");
            assert_eq!(&wav[8..12], b"WAVE", "{kind:?} WAVE");
            let fmt = u16::from_le_bytes([wav[20], wav[21]]);
            let ch = u16::from_le_bytes([wav[22], wav[23]]);
            let sr = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
            let bps = u16::from_le_bytes([wav[34], wav[35]]);
            let data_bytes = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize;
            assert_eq!(fmt, 1, "{kind:?} must be PCM WAV");
            assert_eq!(ch, 1, "{kind:?} must be mono");
            assert_eq!(sr, 48_000, "{kind:?} must be 48 kHz");
            assert_eq!(bps, 16, "{kind:?} must be 16-bit");
            assert_eq!(data_bytes / 2, expected_samples, "{kind:?} sample count");
            assert_eq!(wav.len(), 44 + data_bytes, "{kind:?} exact file length");
        }
    }

    #[test]
    fn cue_state_machine_full_turn_lifecycle_and_playback_drained_done() {
        let mut sm = CueStateMachine::new(CallCueMode::Full, 0.0);

        // 1. Call connects -> listening plays ONCE; subsequent TalkStarted / TalkState(listening) do not repeat it.
        let cmds = sm.on_connected("listening");
        assert_eq!(
            cmds,
            vec![CueCommand::PlayOneShot {
                kind: CueKind::Listening,
                gain: 1.0
            }]
        );
        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "TalkStarted", "id": "t1" }))
                .is_empty()
        );
        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "listening" }))
                .is_empty()
        );

        // 2. User speaks -> nothing plays during user speech.
        assert!(
            sm.on_talk_event(&serde_json::json!({
                "type": "Heard",
                "utterance": 0,
                "text": "what time is it",
                "final": false
            }))
            .is_empty()
        );
        assert!(
            sm.on_talk_event(&serde_json::json!({
                "type": "Heard",
                "utterance": 0,
                "text": "what time is it?",
                "final": true
            }))
            .is_empty()
        );

        // 3. Turn committed -> Submitted itself is silent; Listening -> Thinking fires `sent` and arms 1.2 s timer.
        assert!(
            sm.on_talk_event(&serde_json::json!({
                "type": "Submitted",
                "text": "what time is it?",
                "interrupted": false
            }))
            .is_empty()
        );
        let cmds = sm.on_talk_event(&serde_json::json!({
            "type": "TalkState",
            "state": "thinking"
        }));
        assert_eq!(
            cmds,
            vec![
                CueCommand::PlayOneShot {
                    kind: CueKind::Sent,
                    gain: 1.0
                },
                CueCommand::ArmThinkingTimer {
                    delay_ms: THINKING_LOOP_DELAY_MS
                },
            ]
        );

        // 4. After 1.2 s -> thinking loop starts at -8 dB and arms 30 s thinning timer.
        let cmds = sm.on_thinking_timer();
        assert_eq!(cmds.len(), 2);
        match cmds[0] {
            CueCommand::StartLoop { gain } => {
                assert!((gain - 10.0_f32.powf(-8.0 / 20.0)).abs() < 1e-4);
            }
            other => panic!("expected StartLoop, got {other:?}"),
        }
        assert_eq!(
            cmds[1],
            CueCommand::ArmThinTimer {
                delay_ms: THINKING_LOOP_THIN_AFTER_MS
            }
        );

        // 5. Speech starts -> loop fades out over 120 ms.
        let cmds = sm.on_talk_event(&serde_json::json!({
            "type": "Saying",
            "speech": "sp-1",
            "text": "It is noon."
        }));
        assert_eq!(
            cmds,
            vec![
                CueCommand::CancelThinTimer,
                CueCommand::StopLoop {
                    fade_ms: LOOP_FADE_OUT_MS
                }
            ]
        );
        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "speaking" }))
                .is_empty()
        );
        assert!(sm.on_speech_audio().is_empty());
        assert!(sm.on_playing(Some("sp-1"), false).is_empty());

        // 6. Synthesis finishes and policy returns to listening while native playback is still draining:
        //    `done` MUST wait for `on_playing(None, cut=false)`!
        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "listening" }))
                .is_empty()
        );
        let cmds = sm.on_playing(None, false);
        assert_eq!(
            cmds,
            vec![CueCommand::PlayOneShot {
                kind: CueKind::Done,
                gain: 1.0
            }]
        );

        // 7. Call ends normally -> `ended` fires once.
        let cmds = sm.on_talk_event(&serde_json::json!({
            "type": "TalkFinished",
            "reason": { "reason": "stopped" }
        }));
        assert_eq!(
            cmds,
            vec![CueCommand::PlayOneShot {
                kind: CueKind::Ended,
                gain: 1.0
            }]
        );
        // Subsequent Ended does not double-fire.
        assert!(sm.on_ended("stopped").is_empty());
    }

    #[test]
    fn cue_state_machine_fast_reply_never_starts_thinking_loop_and_thinning_works_after_30s() {
        let mut sm = CueStateMachine::new(CallCueMode::Full, 0.0);
        let _ = sm.on_connected("listening");
        let _ = sm.on_talk_event(
            &serde_json::json!({ "type": "Submitted", "text": "hi", "interrupted": false }),
        );
        let _ = sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "thinking" }));

        // Fast reply arrives before 1.2 s -> cancels timer, never starts loop.
        let cmds =
            sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "speaking" }));
        assert_eq!(cmds, vec![CueCommand::CancelThinkingTimer]);
        assert!(sm.on_thinking_timer().is_empty());

        // Speaking -> Working (tool call after pre-tool sentence) plays `thinking` one-shot + arms 1.2 s timer.
        let cmds =
            sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "working" }));
        assert_eq!(
            cmds,
            vec![
                CueCommand::PlayOneShot {
                    kind: CueKind::Thinking,
                    gain: 1.0
                },
                CueCommand::ArmThinkingTimer {
                    delay_ms: THINKING_LOOP_DELAY_MS
                }
            ]
        );

        // 1.2 s passes -> loop starts.
        let cmds = sm.on_thinking_timer();
        assert!(matches!(cmds[0], CueCommand::StartLoop { .. }));

        // 30 s passes -> continuous loop fades out, thinned 5 s timer armed.
        let cmds = sm.on_thin_timer();
        assert_eq!(
            cmds,
            vec![
                CueCommand::StopLoop {
                    fade_ms: LOOP_FADE_OUT_MS
                },
                CueCommand::ArmThinTimer {
                    delay_ms: THINKING_THIN_INTERVAL_MS
                },
            ]
        );

        // 5 s later -> single quiet ThinkingTick plays + re-arms 5 s timer.
        let cmds = sm.on_thin_timer();
        assert_eq!(cmds.len(), 2);
        assert!(matches!(
            cmds[0],
            CueCommand::PlayOneShot {
                kind: CueKind::ThinkingTick,
                ..
            }
        ));
        assert_eq!(
            cmds[1],
            CueCommand::ArmThinTimer {
                delay_ms: THINKING_THIN_INTERVAL_MS
            }
        );
    }

    #[test]
    fn cue_state_machine_never_fires_during_user_speech_barge_in_or_late_addition() {
        let mut sm = CueStateMachine::new(CallCueMode::Full, 0.0);
        let _ = sm.on_connected("listening");

        // Turn 1: user submits, thinking loop starts, then user speaks (late addition).
        let _ = sm.on_talk_event(
            &serde_json::json!({ "type": "Submitted", "text": "tell me", "interrupted": false }),
        );
        let _ = sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "thinking" }));
        let _ = sm.on_thinking_timer();

        // User starts speaking while thinking -> loop stops immediately (fade_ms: 0), NO other cue.
        let cmds = sm.on_talk_event(&serde_json::json!({
            "type": "Heard",
            "utterance": 1,
            "text": "wait actually",
            "final": false
        }));
        assert_eq!(
            cmds,
            vec![
                CueCommand::CancelThinTimer,
                CueCommand::StopLoop { fade_ms: 0 }
            ]
        );
        // Late-addition cancel transitions Thinking -> Listening while user is speaking: NO `done` cue!
        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "Flush" }))
                .is_empty()
        );
        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "listening" }))
                .is_empty()
        );

        // Turn 2: user submits, agent speaks, user barges in -> Holding -> Flush -> Interrupted -> Listening.
        let _ = sm.on_talk_event(&serde_json::json!({ "type": "Submitted", "text": "wait actually", "interrupted": false }));
        let _ = sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "thinking" }));
        let _ = sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "speaking" }));
        let _ = sm.on_speech_audio();
        let _ = sm.on_playing(Some("sp-2"), false);

        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "Holding", "since_speech_ms": 400 }))
                .is_empty()
        );
        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "holding" }))
                .is_empty()
        );
        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "Flush" }))
                .is_empty()
        );
        assert!(sm.on_playing(None, true).is_empty());
        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "Interrupted", "heard_sentences": 0, "dropped_sentences": 1 }))
                .is_empty()
        );
        assert!(
            sm.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "listening" }))
                .is_empty()
        );
    }

    #[test]
    fn cue_state_machine_modes_off_minimal_full_and_reconnect_and_volume_gain() {
        // Off plays nothing at all.
        let mut off = CueStateMachine::new(CallCueMode::Off, 0.0);
        assert!(off.on_connected("listening").is_empty());
        assert!(
            off.on_talk_event(
                &serde_json::json!({ "type": "Submitted", "text": "x", "interrupted": false })
            )
            .is_empty()
        );
        assert!(
            off.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "thinking" }))
                .is_empty()
        );
        assert!(
            off.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "listening" }))
                .is_empty()
        );
        assert!(off.on_reconnecting(1).is_empty());
        assert!(off.on_ended("error").is_empty());

        // Minimal plays only sent, done, error (no listening, no thinking loop, no ended), at +6 dB gain.
        let mut min = CueStateMachine::new(CallCueMode::Minimal, 6.0);
        let expected_gain = cue_db_to_gain(6.0);
        assert!((expected_gain - 1.9952623).abs() < 1e-4);
        assert!(min.on_connected("listening").is_empty());
        let _ = min.on_talk_event(
            &serde_json::json!({ "type": "Submitted", "text": "x", "interrupted": false }),
        );
        assert_eq!(
            min.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "thinking" })),
            vec![CueCommand::PlayOneShot {
                kind: CueKind::Sent,
                gain: expected_gain
            }]
        );
        assert_eq!(
            min.on_talk_event(&serde_json::json!({ "type": "TalkState", "state": "listening" })),
            vec![CueCommand::PlayOneShot {
                kind: CueKind::Done,
                gain: expected_gain
            }]
        );
        // Reconnecting attempt 1 plays error once; attempt 2 silent; Reattached silent in Minimal.
        assert_eq!(
            min.on_reconnecting(1),
            vec![CueCommand::PlayOneShot {
                kind: CueKind::Error,
                gain: expected_gain
            }]
        );
        assert!(min.on_reconnecting(2).is_empty());
        assert!(min.on_reattached("listening").is_empty());
        assert!(min.on_ended("stopped").is_empty());

        // Full plays listening on Reattached and error on unexpected disconnect.
        let mut full = CueStateMachine::new(CallCueMode::Full, -12.0);
        let low_gain = cue_db_to_gain(-12.0);
        assert!((low_gain - 0.25118864).abs() < 1e-4);
        assert_eq!(
            full.on_connected("listening"),
            vec![CueCommand::PlayOneShot {
                kind: CueKind::Listening,
                gain: low_gain
            }]
        );
        assert_eq!(
            full.on_reconnecting(1),
            vec![CueCommand::PlayOneShot {
                kind: CueKind::Error,
                gain: low_gain
            }]
        );
        assert_eq!(
            full.on_reattached("listening"),
            vec![CueCommand::PlayOneShot {
                kind: CueKind::Listening,
                gain: low_gain
            }]
        );
        assert_eq!(
            full.on_ended("network dropped"),
            vec![CueCommand::PlayOneShot {
                kind: CueKind::Error,
                gain: low_gain
            }]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn controller_fires_thinking_loop_only_after_1200ms_and_stops_on_speech() {
        let bridge = Arc::new(MockBridge::default());
        let ctrl = CallController::new(bridge.clone(), Arc::new(|_, _| {}));

        // Seed an active call directly on the paused Tokio runtime to test real timer scheduling.
        let (audio_tx, _audio_rx) = mpsc::channel(4);
        let (control_tx, _control_rx) = mpsc::unbounded_channel();
        let handle = CallSessionHandle {
            audio_tx,
            control_tx,
            net_notify: Arc::new(Notify::new()),
            stop: CancellationToken::new(),
            snapshot: Arc::new(Mutex::new(CallSnapshot::default())),
        };
        *ctrl.active.lock() = Some(ActiveCall {
            generation: 1,
            handle,
            app_ending: false,
            cues: CueStateMachine::new(CallCueMode::Full, 0.0),
            rt: tokio::runtime::Handle::current(),
            thinking_timer: None,
            thin_timer: None,
        });

        ctrl.handle_session_event(
            1,
            CallEvent::Connected {
                talk_id: "t1".into(),
                session_id: "s1".into(),
                state: "listening".into(),
            },
        );
        ctrl.handle_session_event(
            1,
            CallEvent::TalkEvent {
                event: serde_json::json!({ "type": "Submitted", "text": "hello", "interrupted": false }),
            },
        );
        ctrl.handle_session_event(
            1,
            CallEvent::TalkEvent {
                event: serde_json::json!({ "type": "TalkState", "state": "thinking" }),
            },
        );
        // Let the spawned sleep task register its 1200 ms timer at t = 0 before advancing paused time.
        tokio::task::yield_now().await;

        // At 1100 ms: listening + sent have played, thinking loop MUST NOT have started yet!
        tokio::time::advance(Duration::from_millis(1_100)).await;
        tokio::task::yield_now().await;
        {
            let cues = bridge.cues.lock();
            assert_eq!(
                cues.len(),
                2,
                "only listening + sent before 1.2 s: {cues:?}"
            );
            assert_eq!(
                cues[0],
                BridgeCueCall::Play {
                    len: C_LISTENING_WAV.len(),
                    gain: 1.0,
                    looping: false
                }
            );
            assert_eq!(
                cues[1],
                BridgeCueCall::Play {
                    len: C_SENT_WAV.len(),
                    gain: 1.0,
                    looping: false
                }
            );
        }

        // Advance past 1200 ms -> thinking loop starts with looping=true!
        tokio::time::advance(Duration::from_millis(150)).await;
        tokio::task::yield_now().await;
        {
            let cues = bridge.cues.lock();
            assert_eq!(cues.len(), 3, "thinking loop starts after 1.2 s: {cues:?}");
            match cues[2] {
                BridgeCueCall::Play {
                    len,
                    gain,
                    looping: true,
                } => {
                    assert_eq!(len, C_THINKING_LOOP_WAV.len());
                    assert!((gain - 10.0_f32.powf(-8.0 / 20.0)).abs() < 1e-4);
                }
                ref other => panic!("expected looping ThinkingLoop, got {other:?}"),
            }
        }

        // Speech starts -> loop stops with 120 ms fade!
        ctrl.handle_session_event(
            1,
            CallEvent::TalkEvent {
                event: serde_json::json!({ "type": "Saying", "speech": "sp-1", "text": "Hi." }),
            },
        );
        assert_eq!(
            bridge.cues.lock().last(),
            Some(&BridgeCueCall::StopLoop {
                fade_ms: LOOP_FADE_OUT_MS
            })
        );

        // Return to listening after native playback drains -> `done` fires!
        ctrl.handle_session_event(
            1,
            CallEvent::SpeechAudio {
                id: "sp-1".into(),
                session: "s1".into(),
                seq: 0,
                opus: STANDARD.encode([1u8, 2, 3]),
            },
        );
        ctrl.on_native_playing(Some("sp-1".into()), false);
        ctrl.handle_session_event(
            1,
            CallEvent::TalkEvent {
                event: serde_json::json!({ "type": "TalkState", "state": "listening" }),
            },
        );
        // Not yet drained -> no done cue yet.
        assert_eq!(bridge.cues.lock().len(), 4);
        ctrl.on_native_playing(None, false);
        assert_eq!(
            bridge.cues.lock().last(),
            Some(&BridgeCueCall::Play {
                len: C_DONE_WAV.len(),
                gain: 1.0,
                looping: false
            })
        );
    }

    #[test]
    fn talk_start_params_and_config_parse_with_and_without_open_with() {
        // Without open_with: exact 3-element legacy RPC params array.
        assert_eq!(
            build_talk_start_params("sess-1", 16_000, None),
            serde_json::json!(["sess-1", "client", 16_000])
        );

        // With open_with: 4th parameter carries { kind: "needs_you", attention }.
        let ow = TalkOpenWith::NeedsYou {
            attention: "attn-42".into(),
        };
        assert_eq!(
            build_talk_start_params("sess-1", 16_000, Some(&ow)),
            serde_json::json!([
                "sess-1",
                "client",
                16_000,
                { "kind": "needs_you", "attention": "attn-42" }
            ])
        );

        // Deserialize both camelCase `openWith` (from TS) and snake_case `open_with`, and reject blank attention.
        let key_b64 = b64(&[7u8; 32]);
        let camel: CallLinkConfig = serde_json::from_value(serde_json::json!({
            "relayUrl": "ws://127.0.0.1:1234",
            "engineId": key_b64,
            "engineName": "Mac",
            "sessionId": "sess-1",
            "sampleRate": 16_000,
            "devicePrivateB64": key_b64,
            "openWith": { "kind": "needs_you", "attention": " attn-99 " }
        }))
        .unwrap();
        let parsed = camel.parse().unwrap();
        assert_eq!(
            parsed.open_with,
            Some(TalkOpenWith::NeedsYou {
                attention: "attn-99".into()
            })
        );

        let snake: CallLinkConfig = serde_json::from_value(serde_json::json!({
            "relayUrl": "ws://127.0.0.1:1234",
            "engineId": key_b64,
            "engineName": "Mac",
            "sessionId": "sess-1",
            "sampleRate": 16_000,
            "devicePrivateB64": key_b64,
            "open_with": { "kind": "needs_you", "attention": "attn-snake" }
        }))
        .unwrap();
        assert_eq!(
            snake.parse().unwrap().open_with,
            Some(TalkOpenWith::NeedsYou {
                attention: "attn-snake".into()
            })
        );

        let blank: CallLinkConfig = serde_json::from_value(serde_json::json!({
            "relayUrl": "ws://127.0.0.1:1234",
            "engineId": key_b64,
            "engineName": "Mac",
            "sessionId": "sess-1",
            "sampleRate": 16_000,
            "devicePrivateB64": key_b64,
            "openWith": { "kind": "needs_you", "attention": "   " }
        }))
        .unwrap();
        assert!(blank.parse().is_err());
    }

    #[tokio::test]
    async fn call_session_forwards_open_with_to_talk_start_and_omits_when_absent() {
        let mut dev_priv = [0u8; 32];
        rand::fill(&mut dev_priv);
        let dev_id = Identity::from_private(dev_priv);
        let mock = MockEngine::spawn(dev_id.public, false).await;

        let make_cfg = |session_id: &str, open_with: Option<TalkOpenWith>| CallLinkConfig {
            relay_url: mock.relay_url.clone(),
            engine_id: mock.engine_id.clone(),
            engine_name: "Mac Studio".into(),
            session_id: session_id.into(),
            sample_rate: 16_000,
            device_private_b64: b64(&dev_priv),
            device_mlkem_seed_b64: None,
            device_mldsa_seed_b64: None,
            engine_mlkem_pub_b64: None,
            engine_mldsa_pub_b64: None,
            cue_mode: CallCueMode::Off,
            cue_volume_db: 0.0,
            open_with,
        };

        let timing = CallTiming {
            initial_backoff: Duration::from_millis(20),
            max_backoff: Duration::from_millis(100),
            reconnect_budget: Duration::from_secs(5),
            ..CallTiming::default()
        };

        // 1. Standard call WITHOUT open_with -> exact 3-element talk_start params.
        let (ev_tx1, mut ev_rx1) = mpsc::unbounded_channel();
        let h1 = CallSession::start_on(
            &tokio::runtime::Handle::current(),
            make_cfg("sess-standard", None),
            timing,
            Arc::new(move |ev| {
                let _ = ev_tx1.send(ev);
            }),
        )
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(ev) = ev_rx1.recv().await {
                if matches!(ev, CallEvent::Connected { .. }) {
                    break;
                }
            }
        })
        .await
        .expect("standard call must connect");
        h1.stop();
        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = ev_rx1.recv().await {
                if matches!(ev, CallEvent::Ended { .. }) {
                    break;
                }
            }
        })
        .await;

        // 2. Call-me call WITH open_with -> 4-element talk_start params including open_with.
        let (ev_tx2, mut ev_rx2) = mpsc::unbounded_channel();
        let h2 = CallSession::start_on(
            &tokio::runtime::Handle::current(),
            make_cfg(
                "sess-needs-you",
                Some(TalkOpenWith::NeedsYou {
                    attention: "attn-777".into(),
                }),
            ),
            timing,
            Arc::new(move |ev| {
                let _ = ev_tx2.send(ev);
            }),
        )
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(ev) = ev_rx2.recv().await {
                if matches!(ev, CallEvent::Connected { .. }) {
                    break;
                }
            }
        })
        .await
        .expect("open_with call must connect");
        h2.stop();
        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = ev_rx2.recv().await {
                if matches!(ev, CallEvent::Ended { .. }) {
                    break;
                }
            }
        })
        .await;

        let recorded = mock.talk_start_params.lock().clone();
        assert_eq!(
            recorded.len(),
            2,
            "expected 2 talk_start calls, got {recorded:?}"
        );
        assert_eq!(
            recorded[0],
            vec![
                serde_json::json!("sess-standard"),
                serde_json::json!("client"),
                serde_json::json!(16_000),
            ],
            "standard call must not send extra open_with param"
        );
        assert_eq!(
            recorded[1],
            vec![
                serde_json::json!("sess-needs-you"),
                serde_json::json!("client"),
                serde_json::json!(16_000),
                serde_json::json!({ "kind": "needs_you", "attention": "attn-777" }),
            ],
            "call-me call must forward open_with as 4th talk_start param"
        );
        mock.shutdown.cancel();
    }
}
