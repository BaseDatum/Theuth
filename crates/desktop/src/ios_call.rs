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
        Ok(ParsedLink {
            relay_url: self.relay_url.trim_end_matches('/').to_owned(),
            engine_pub,
            engine_mlkem_pub,
            engine_mldsa_pub,
            identity,
            engine_name: self.engine_name.clone(),
            session_id: self.session_id.clone(),
            sample_rate: self.sample_rate,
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
    net_notify: Arc<Notify>,
    stop: CancellationToken,
    snapshot: Arc<Mutex<CallSnapshot>>,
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
            let (handle, prepared) = CallSession::prepare(config, timing, on_event)
                .map_err(|e| e.to_string())?;
            let snap = handle.status();
            *active = Some(ActiveCall {
                generation,
                handle,
                app_ending: false,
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

    pub(crate) fn start(
        self: &Arc<Self>,
        config: CallLinkConfig,
    ) -> Result<CallSnapshot, String> {
        self.start_on(call_runtime().handle(), config, CallTiming::default())
    }

    fn handle_session_event(&self, generation: u64, ev: CallEvent) {
        match ev {
            CallEvent::Connected {
                talk_id,
                session_id,
                state,
            } => {
                tracing::info!(generation, %talk_id, %session_id, %state, "ios_call: connected");
                self.bridge.report_connected();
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
                (self.ui_emit)(
                    CALL_EVENT_NAME,
                    serde_json::json!({
                        "kind": "reconnecting",
                        "attempt": attempt,
                    }),
                );
            }
            CallEvent::Reattached { talk_id, state } => {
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
                let end_remote = {
                    let mut guard = self.active.lock();
                    if guard.as_ref().is_some_and(|a| a.generation == generation) {
                        let old = guard.take().expect("checked");
                        !old.app_ending
                    } else {
                        false
                    }
                };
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
        let handle = {
            let mut guard = self.active.lock();
            let Some(active) = guard.as_mut() else {
                return;
            };
            active.app_ending = true;
            active.handle.stop();
            guard.take()
        };
        if handle.is_some() {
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
        if let Some(a) = active {
            a.handle.stop();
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
        }
        (self.ui_emit)(
            CALL_EVENT_NAME,
            serde_json::json!({
                "kind": "mute_changed",
                "muted": muted,
            }),
        );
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
        tracing::warn!(had_active = active.is_some(), "ios_call: native CallKit call_failed");
        if let Some(a) = active {
            a.handle.stop();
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
        tracing::info!(active = self.active.lock().is_some(), "ios_call: CallKit AVAudioSession activated");
        (self.ui_emit)(
            CALL_EVENT_NAME,
            serde_json::json!({
                "kind": "audio_activated",
            }),
        );
    }

    pub(crate) fn on_native_audio_deactivated(&self) {
        tracing::info!(active = self.active.lock().is_some(), "ios_call: CallKit AVAudioSession deactivated");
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

    pub(crate) fn on_native_playing(&self, speech: Option<String>, cut: bool) {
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
    use tauri_plugin_call::models::NativeCallAction;
    use tauri_plugin_call::native;

    use super::{CallAudioBridge, CallController};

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
        tracing::info!(satisfied = (satisfied != 0), "ios_call: NWPathMonitor path changed");
        if satisfied != 0 {
            ctrl.on_native_network_change();
        }
    }

    unsafe extern "C" fn on_playing_cb(
        _ctx: *mut c_void,
        speech_id: *const c_char,
        cut: i32,
    ) {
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
    ios_bridge::controller()?.start(config)
}

#[cfg(target_os = "ios")]
#[tauri::command]
pub fn call_stop() -> Result<(), String> {
    if let Ok(ctrl) = ios_bridge::controller() {
        ctrl.stop_from_app();
    }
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
    audio_rx: mpsc::Receiver<AudioFrame>,
    net_notify: Arc<Notify>,
    stop: CancellationToken,
    snapshot: Arc<Mutex<CallSnapshot>>,
    on_event: Arc<dyn Fn(CallEvent) + Send + Sync>,
}

impl PreparedSession {
    fn spawn_on(self, rt: &tokio::runtime::Handle) {
        rt.spawn(async move {
            run_session(
                self.parsed,
                self.timing,
                self.audio_rx,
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
            net_notify: net_notify.clone(),
            stop: stop.clone(),
            snapshot: snapshot.clone(),
        };
        let prepared = PreparedSession {
            parsed,
            timing,
            audio_rx,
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
        Self::start_on(call_runtime().handle(), config, CallTiming::default(), on_event)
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

    let (mut ws, _) = tokio::time::timeout(timing.dial_timeout, tokio_tungstenite::connect_async(req))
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
                    return Err(ConnectErr::Transient("relay closed before presence".to_owned()));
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
            complete_v3(&mut ws, hs, &msg1, &parsed.identity, dsa, timing.handshake_timeout).await?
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
    match conn.call_rpc("subscribe_topics", topics, timeout, ctx).await? {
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
    audio_rx: &mut mpsc::Receiver<AudioFrame>,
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
            Some(frame) = audio_rx.recv() => {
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

async fn run_session(
    parsed: ParsedLink,
    timing: CallTiming,
    mut audio_rx: mpsc::Receiver<AudioFrame>,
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

    if let Err(e) = subscribe_talk_events(&mut conn, &parsed.session_id, timing.handshake_timeout, &mut ctx).await {
        tracing::warn!(error = %e, "ios_call: subscribe failed");
        let _ = conn.ws.close(None).await;
        finish_session(&snapshot, &on_event, &e);
        return;
    }

    let talk_id = match conn
        .call_rpc(
            "talk_start",
            serde_json::json!([parsed.session_id, "client", parsed.sample_rate]),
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
            match pump_connection(c, &talk_id, timing, &mut audio_rx, &net_notify, &stop, &mut ctx).await {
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

            if let Err(e) =
                subscribe_talk_events(&mut next_conn, &parsed.session_id, timing.handshake_timeout, &mut ctx)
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
            let pong_received = Arc::new(AtomicBool::new(false));
            let stop_received = Arc::new(AtomicBool::new(false));
            let drop_first_conn = Arc::new(Notify::new());
            let expire_on_drop = Arc::new(AtomicBool::new(false));
            let shutdown = CancellationToken::new();

            let active_talk_id: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));

            let s_conns = connections.clone();
            let s_reattach = reattach_calls.clone();
            let s_audio = audio_frames.clone();
            let s_pong = pong_received.clone();
            let s_stop = stop_received.clone();
            let s_drop = drop_first_conn.clone();
            let s_expire = expire_on_drop.clone();
            let s_shutdown = shutdown.clone();
            let s_talk = active_talk_id.clone();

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
                    let pong = s_pong.clone();
                    let stop = s_stop.clone();
                    let drop_notify = s_drop.clone();
                    let expire = s_expire.clone();
                    let talk_slot = s_talk.clone();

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

                        let send_json =
                            |transport: &mut snow::TransportState,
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
                                    let params = req["params"].as_array().cloned().unwrap_or_default();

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
                                            let session =
                                                params[0].as_str().unwrap_or("").to_owned();
                                            let tid = uuid::Uuid::now_v7().to_string();
                                            *talk_slot.lock() = Some((tid.clone(), session.clone()));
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
                                            let played_seq =
                                                params.get(2).and_then(|v| v.as_u64()).map(|n| n as u32);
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
                                        _ => {}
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
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("SUPER_SECRET"));
        assert!(cfg.parse().is_err());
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
}
