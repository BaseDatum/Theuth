//! iOS embedded voice STT backed by Apple's on-device `SpeechAnalyzer` (`crates/voice-apple`).
//!
//! Default STT on iPhone/iPad (`docs/design/247-apple-speech-stt.md`): transcribes voice notes
//! (`transcribe`) and live dictation (`dictation_start` / `dictation_audio` / `dictation_stop`)
//! strictly on-device with zero downloaded speech models and without pulling ONNX/Parakeet/PocketTTS
//! into the iOS binary.

#![cfg(target_os = "ios")]

use std::path::PathBuf;
use std::sync::mpsc;

use base64::Engine as _;
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use parking_lot::Mutex;
use rpc_core::{Server, failed, peer};
use runtime::{Plugin, Runtime};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wire::{RuntimeWire as _, WireEvent};

/// Wire-compatible `voice::Transcript`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct IosTranscript {
    /// Recognized text.
    pub text: String,
    /// Audio duration in milliseconds.
    pub duration_ms: u64,
}

/// Wire-compatible `voice::ModelState`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum IosModelState {
    /// Not downloaded.
    Missing,
    /// Loading.
    Loading,
    /// Ready to transcribe.
    Ready,
    /// Unavailable or failed.
    Failed {
        /// Visible reason.
        message: String,
    },
}

/// Wire-compatible `voice::FinishReason`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum IosFinishReason {
    /// Finished cleanly.
    Done,
    /// Stopped early.
    Stopped,
    /// Failed with a message.
    Error {
        /// What went wrong.
        message: String,
    },
}

/// Wire-compatible `voice::VoiceStatus`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct IosVoiceStatus {
    /// TTS model state (iOS has no local TTS checkpoint).
    pub model: IosModelState,
    /// Active STT engine label.
    pub accelerator: String,
    /// Configured voice name.
    pub voice: String,
    /// Available TTS voices.
    pub voices: Vec<String>,
    /// Active TTS utterance id.
    pub speaking: Option<Uuid>,
    /// Queued TTS utterance ids.
    pub queued: Vec<Uuid>,
    /// Preferred input devices.
    pub input_devices: Vec<String>,
}

/// Wire-compatible `voice::DictationState`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct IosDictationState {
    /// On-device Apple speech readiness.
    pub model: IosModelState,
    /// Running dictation id, if any.
    pub active: Option<Uuid>,
    /// Input device name (`None` on iOS remote/webview capture).
    pub input_device: Option<String>,
    /// Last dictation timings.
    pub last: Option<serde_json::Value>,
}

/// Wire-compatible `voice::apple::AppleState`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum IosAppleState {
    /// Unavailable on this OS or locale.
    Unavailable {
        /// Visible reason.
        reason: String,
    },
    /// Ready on-device for `locale`.
    Ready {
        /// Resolved locale identifier.
        locale: String,
    },
}

/// Wire-compatible `voice::apple::AppleStatus`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct IosAppleStatus {
    /// True iff on-device Apple speech is ready.
    pub available: bool,
    /// State details.
    pub state: IosAppleState,
}

/// Wire-compatible `voice::mlx::MlxStatus` for `voice_mlx_status` on iOS.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct IosSttStatus {
    /// Active STT engine (`"apple"` by default on iOS).
    pub engine: String,
    /// MLX is macOS-only.
    pub available: bool,
    /// MLX state (`unavailable`).
    pub state: serde_json::Value,
    /// Apple on-device SpeechAnalyzer state.
    pub apple: IosAppleStatus,
}

/// Wire-compatible subset of `voice::VoiceEvent` emitted on `"voice.events"`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum IosVoiceEvent {
    /// Dictation readiness update.
    DictationModel {
        /// Readiness state.
        state: IosModelState,
    },
    /// Dictation stream opened.
    DictationStarted {
        /// Dictation id.
        id: Uuid,
    },
    /// RMS levels for the waveform.
    DictationLevel {
        /// Dictation id.
        id: Uuid,
        /// 20 ms RMS windows, 0.0–1.0.
        levels: Vec<f32>,
    },
    /// Partial or finalized transcript text.
    DictationText {
        /// Dictation id.
        id: Uuid,
        /// Utterance index.
        utterance: u32,
        /// Raw text so far.
        text: String,
        /// True once finalized.
        #[serde(rename = "final")]
        is_final: bool,
        /// Shaped text (on iOS, Apple SpeechAnalyzer already returns punctuated, cased text).
        shaped: String,
        /// End command (none on iOS slim path).
        command: Option<serde_json::Value>,
        /// Shaping actions.
        actions: Vec<serde_json::Value>,
    },
    /// Dictation ended.
    DictationFinished {
        /// Dictation id.
        id: Uuid,
        /// Completion reason.
        reason: IosFinishReason,
    },
}

impl WireEvent for IosVoiceEvent {
    const TOPIC: &'static str = "voice.events";
    const DROP: &'static [&'static str] = &["DictationText"];
}

/// Commands delivered to the active streaming `AppleStream` worker thread.
enum StreamCmd {
    Push(Vec<f32>),
    Stop(tokio::sync::oneshot::Sender<anyhow::Result<voice_apple::Transcript>>),
}

struct ActiveDictation {
    id: Uuid,
    sample_rate: u32,
    tx: mpsc::Sender<StreamCmd>,
}

/// Runtime extension holding the single active iOS dictation session (one mic at a time).
#[derive(Clone, Default)]
struct IosVoiceState {
    active: std::sync::Arc<Mutex<Option<ActiveDictation>>>,
}

fn apple_status() -> IosAppleStatus {
    let raw = voice_apple::status(None);
    if raw.available {
        IosAppleStatus {
            available: true,
            state: IosAppleState::Ready {
                locale: raw.locale.unwrap_or_else(|| "system".into()),
            },
        }
    } else {
        IosAppleStatus {
            available: false,
            state: IosAppleState::Unavailable {
                reason: raw
                    .reason
                    .unwrap_or_else(|| "Apple on-device speech recognition is unavailable".into()),
            },
        }
    }
}

fn model_state_from_apple(st: &IosAppleStatus) -> IosModelState {
    match &st.state {
        IosAppleState::Ready { .. } => IosModelState::Ready,
        IosAppleState::Unavailable { reason } => IosModelState::Failed {
            message: reason.clone(),
        },
    }
}

/// iOS voice plugin: declares `"voice.events"` and publishes initial Apple STT readiness.
pub struct IosVoicePlugin;

#[async_trait]
impl Plugin for IosVoicePlugin {
    fn name(&self) -> &'static str {
        "voice"
    }

    async fn declare_wire(&mut self, rt: &Runtime) -> anyhow::Result<()> {
        rt.register_wire_event::<IosVoiceEvent>().await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        let _ = rt.extension(IosVoiceState::default);
        let st = tokio::task::spawn_blocking(apple_status)
            .await
            .unwrap_or_else(|_| IosAppleStatus {
                available: false,
                state: IosAppleState::Unavailable {
                    reason: "failed to probe Apple SpeechAnalyzer".into(),
                },
            });
        match &st.state {
            IosAppleState::Ready { locale } => {
                tracing::info!(
                    %locale,
                    "ios-voice: Apple SpeechAnalyzer ready on-device (no model download)"
                );
            }
            IosAppleState::Unavailable { reason } => {
                tracing::warn!(%reason, "ios-voice: Apple SpeechAnalyzer unavailable");
            }
        }
        rt.publish(IosVoiceEvent::DictationModel {
            state: model_state_from_apple(&st),
        })
        .await;
        Ok(())
    }
}

/// Slim iOS voice STT RPC surface backed by `voice-apple`.
#[rpc_core_macros::rpc_descriptors(owner = "talk", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server)]
pub trait IosVoiceApi {
    /// Voice status on iOS (Apple on-device STT, no local TTS checkpoint).
    #[method(name = "voice_status")]
    async fn voice_status(&self) -> RpcResult<IosVoiceStatus>;

    /// STT engine status on iOS (`engine: "apple"`, live Apple SpeechAnalyzer readiness).
    #[method(name = "voice_mlx_status")]
    async fn voice_mlx_status(&self) -> RpcResult<IosSttStatus>;

    /// STT backend switch on iOS (Apple on-device is the only built-in backend on phone).
    #[method(name = "set_stt_engine")]
    async fn set_stt_engine(&self, engine: String) -> RpcResult<()>;

    /// Transcribe an attachment audio file on-device via Apple SpeechAnalyzer + FluidAudio.
    #[method(name = "transcribe")]
    async fn transcribe(&self, path: PathBuf) -> RpcResult<IosTranscript>;

    /// Report on-device Apple STT readiness (zero model downloads).
    #[method(name = "dictation_prewarm", with_extensions)]
    async fn dictation_prewarm(&self) -> RpcResult<IosModelState>;

    /// Start streaming on-device dictation via Apple SpeechAnalyzer + FluidAudio.
    #[method(name = "dictation_start", with_extensions)]
    async fn dictation_start(
        &self,
        sample_rate: Option<u32>,
        opts: Option<serde_json::Value>,
    ) -> RpcResult<Uuid>;

    /// Push base64 little-endian mono i16 PCM into the active iOS dictation stream.
    #[method(name = "dictation_audio", with_extensions)]
    async fn dictation_audio(&self, id: Uuid, pcm: String) -> RpcResult<()>;

    /// Finalize and stop an active iOS dictation stream.
    #[method(name = "dictation_stop", with_extensions)]
    async fn dictation_stop(&self, id: Uuid) -> RpcResult<()>;

    /// Current iOS dictation readiness and active dictation id.
    #[method(name = "dictation_status", with_extensions)]
    async fn dictation_status(&self) -> RpcResult<IosDictationState>;
}

/// Build the described RPC module for `ios_engine::ios_rpc_composition`.
pub fn rpc_module(server: Server) -> rpc_core::DescribedModule<Server> {
    rpc_core::DescribedModule::new(IosVoiceApiServer::into_rpc(server), rpc_descriptors())
        .expect("ios voice RPC descriptors")
}

async fn finish_active(rt: &Runtime, state: &IosVoiceState, id: Uuid) {
    let entry = {
        let mut g = state.active.lock();
        if g.as_ref().is_some_and(|a| a.id == id) {
            g.take()
        } else {
            None
        }
    };
    let Some(active) = entry else { return };
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    let _ = active.tx.send(StreamCmd::Stop(reply_tx));
    let reason = match reply_rx.await {
        Ok(Ok(transcript)) => {
            let trimmed = transcript.text.trim().to_owned();
            if !trimmed.is_empty() {
                rt.publish(IosVoiceEvent::DictationText {
                    id,
                    utterance: 0,
                    text: trimmed.clone(),
                    is_final: true,
                    shaped: trimmed,
                    command: None,
                    actions: Vec::new(),
                })
                .await;
            }
            IosFinishReason::Done
        }
        Ok(Err(e)) => IosFinishReason::Error {
            message: format!("{e:#}"),
        },
        Err(_) => IosFinishReason::Done,
    };
    rt.publish(IosVoiceEvent::DictationFinished { id, reason })
        .await;
}

#[async_trait]
impl IosVoiceApiServer for Server {
    async fn voice_status(&self) -> RpcResult<IosVoiceStatus> {
        Ok(IosVoiceStatus {
            model: IosModelState::Missing,
            accelerator: "apple-speech-analyzer".into(),
            voice: String::new(),
            voices: Vec::new(),
            speaking: None,
            queued: Vec::new(),
            input_devices: Vec::new(),
        })
    }

    async fn voice_mlx_status(&self) -> RpcResult<IosSttStatus> {
        let apple = tokio::task::spawn_blocking(apple_status)
            .await
            .map_err(|e| failed(e.to_string()))?;
        Ok(IosSttStatus {
            engine: "apple".into(),
            available: false,
            state: serde_json::json!({
                "state": "unavailable",
                "reason": "MLX Parakeet is macOS-only; iOS uses Apple SpeechAnalyzer on-device",
            }),
            apple,
        })
    }

    async fn set_stt_engine(&self, engine: String) -> RpcResult<()> {
        if engine == "apple" {
            Ok(())
        } else {
            Err(failed(
                "iOS uses Apple on-device speech recognition (no downloaded speech models)",
            ))
        }
    }

    async fn transcribe(&self, path: PathBuf) -> RpcResult<IosTranscript> {
        let real =
            std::fs::canonicalize(&path).map_err(|e| failed(format!("{}: {e}", path.display())))?;
        let inbox = std::fs::canonicalize(self.rt.data_dir.join("attachments"));
        if !inbox.is_ok_and(|dir| real.starts_with(dir)) {
            return Err(failed(format!("{}: not an attachment", path.display())));
        }
        let transcript =
            tokio::task::spawn_blocking(move || voice_apple::transcribe_file(&real, None))
                .await
                .map_err(|e| failed(e.to_string()))?
                .map_err(|e| failed(format!("{e:#}")))?;
        Ok(IosTranscript {
            text: transcript.text,
            duration_ms: transcript.duration_ms,
        })
    }

    async fn dictation_prewarm(&self, ext: &Extensions) -> RpcResult<IosModelState> {
        peer(ext)?;
        let st = tokio::task::spawn_blocking(apple_status)
            .await
            .map_err(|e| failed(e.to_string()))?;
        let state = model_state_from_apple(&st);
        self.rt
            .publish(IosVoiceEvent::DictationModel {
                state: state.clone(),
            })
            .await;
        Ok(state)
    }

    async fn dictation_start(
        &self,
        ext: &Extensions,
        sample_rate: Option<u32>,
        _opts: Option<serde_json::Value>,
    ) -> RpcResult<Uuid> {
        let p = peer(ext)?;
        let rate = sample_rate.unwrap_or(16_000);
        if !rate.is_multiple_of(50) || !(8_000..=192_000).contains(&rate) {
            return Err(failed(format!(
                "sample rate {rate} is not a multiple of 50 in 8–192 kHz"
            )));
        }

        let state = self.rt.extension(IosVoiceState::default);
        // Stop any existing dictation cleanly before starting a new one.
        let prev_id = state.active.lock().as_ref().map(|a| a.id);
        if let Some(old_id) = prev_id {
            finish_active(&self.rt, &state, old_id).await;
        }

        let id = Uuid::now_v7();
        let rt = self.rt.clone();
        let handle = tokio::runtime::Handle::current();
        let (cmd_tx, cmd_rx) = mpsc::channel::<StreamCmd>();
        let (open_tx, open_rx) = tokio::sync::oneshot::channel::<anyhow::Result<()>>();

        std::thread::Builder::new()
            .name("ios-apple-stt".into())
            .spawn(move || {
                let emit_rt = rt.clone();
                let emit_handle = handle.clone();
                let opened = voice_apple::AppleStream::open(rate, None, move |text, is_final| {
                    let trimmed = text.trim().to_owned();
                    if trimmed.is_empty() {
                        return;
                    }
                    let rt2 = emit_rt.clone();
                    emit_handle.spawn(async move {
                        rt2.publish(IosVoiceEvent::DictationText {
                            id,
                            utterance: 0,
                            text: trimmed.clone(),
                            is_final,
                            shaped: trimmed,
                            command: None,
                            actions: Vec::new(),
                        })
                        .await;
                    });
                });
                let mut stream = match opened {
                    Ok(s) => {
                        let _ = open_tx.send(Ok(()));
                        s
                    }
                    Err(e) => {
                        let _ = open_tx.send(Err(e));
                        return;
                    }
                };
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        StreamCmd::Push(pcm) => {
                            if let Err(e) = stream.push(&pcm) {
                                tracing::warn!("ios-voice: stream push failed: {e:#}");
                            }
                        }
                        StreamCmd::Stop(reply) => {
                            let res = stream.finish();
                            let _ = reply.send(res);
                            return;
                        }
                    }
                }
            })
            .map_err(|e| failed(format!("failed to spawn Apple STT thread: {e}")))?;

        open_rx
            .await
            .map_err(|_| failed("Apple STT worker exited before opening"))?
            .map_err(|e| failed(format!("{e:#}")))?;

        *state.active.lock() = Some(ActiveDictation {
            id,
            sample_rate: rate,
            tx: cmd_tx,
        });
        self.rt
            .publish(IosVoiceEvent::DictationStarted { id })
            .await;

        let rt_drop = self.rt.clone();
        let state_drop = state.clone();
        tokio::spawn(async move {
            p.closed().await;
            finish_active(&rt_drop, &state_drop, id).await;
        });

        Ok(id)
    }

    async fn dictation_audio(&self, ext: &Extensions, id: Uuid, pcm: String) -> RpcResult<()> {
        peer(ext)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(pcm)
            .map_err(|e| failed(format!("bad base64: {e}")))?;
        if bytes.len() % 2 != 0 {
            return Err(failed("pcm must be little-endian i16"));
        }
        let samples: Vec<f32> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b) as f32 / i16::MAX as f32)
            .collect();

        let state = self.rt.extension(IosVoiceState::default);
        let (tx, sample_rate) = {
            let g = state.active.lock();
            match g.as_ref() {
                Some(a) if a.id == id => (a.tx.clone(), a.sample_rate),
                _ => return Err(failed("not dictating")),
            }
        };

        // Compute 20 ms RMS windows for the live waveform.
        let win = (sample_rate / 50).max(1) as usize;
        let levels: Vec<f32> = samples
            .chunks(win)
            .map(|c| {
                let sum: f32 = c.iter().map(|s| s * s).sum();
                (sum / c.len() as f32).sqrt().clamp(0.0, 1.0)
            })
            .collect();
        if !levels.is_empty() {
            self.rt
                .publish(IosVoiceEvent::DictationLevel { id, levels })
                .await;
        }
        tx.send(StreamCmd::Push(samples))
            .map_err(|_| failed("dictation stream closed"))
    }

    async fn dictation_stop(&self, ext: &Extensions, id: Uuid) -> RpcResult<()> {
        peer(ext)?;
        let state = self.rt.extension(IosVoiceState::default);
        finish_active(&self.rt, &state, id).await;
        Ok(())
    }

    async fn dictation_status(&self, ext: &Extensions) -> RpcResult<IosDictationState> {
        peer(ext)?;
        let st = tokio::task::spawn_blocking(apple_status)
            .await
            .map_err(|e| failed(e.to_string()))?;
        let state = self.rt.extension(IosVoiceState::default);
        let active = state.active.lock().as_ref().map(|a| a.id);
        Ok(IosDictationState {
            model: model_state_from_apple(&st),
            active,
            input_device: None,
            last: None,
        })
    }
}
