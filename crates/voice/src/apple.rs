//! Apple on-device speech recognition backend (`docs/design/247-apple-speech-stt.md`).
//!
//! Wraps [`voice_apple`] (Swift `VoiceAppleShim`: FluidAudio `AudioConverter`/`AudioStream` +
//! Apple's `SpeechAnalyzer`/`SpeechTranscriber` on macOS 26+ / iOS 26+) as a whole-utterance and
//! whole-clip STT backend beside ONNX and MLX.
//!
//! Strictly on-device: never sends audio to Apple's servers. On older OS releases, non-Apple
//! targets, or locales without an installed on-device speech model, [`status`] reports
//! [`AppleState::Unavailable`] with a visible reason and callers fall back to ONNX.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::mlx::{Whole, deadline_for};

const MODEL_RATE: u32 = 16_000;

/// Readiness state of Apple's on-device `SpeechAnalyzer` backend (247 §3, §6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AppleState {
    /// Cannot run on-device here (non-Apple OS, OS older than macOS 26 / iOS 26, or locale lacks an installed on-device model).
    Unavailable {
        /// Human-readable reason surfaced in Settings › Voice and engine logs.
        reason: String,
    },
    /// Ready to transcribe on-device for `locale` with no model download.
    Ready {
        /// Resolved system locale identifier (e.g. `en_US`).
        locale: String,
    },
}

/// Snapshot embedded in [`crate::mlx::MlxStatus`] (`voice_mlx_status`) so Settings › Voice can
/// offer Apple Speech and explain any fallback without an extra required RPC method.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AppleStatus {
    /// True iff Apple's on-device recognizer can transcribe right now.
    pub available: bool,
    /// Readiness or visible unavailable reason.
    pub state: AppleState,
}

impl Default for AppleStatus {
    fn default() -> Self {
        Self {
            available: false,
            state: AppleState::Unavailable {
                reason: "Apple speech recognition requires macOS 26 or iOS 26".into(),
            },
        }
    }
}

/// True when the Apple Swift shim is compiled into this target (`macos` or `ios`).
pub const fn compiled() -> bool {
    voice_apple::compiled()
}

/// Convert a raw [`voice_apple::Status`] into [`AppleStatus`].
pub fn status_from_raw(raw: voice_apple::Status) -> AppleStatus {
    if raw.available {
        AppleStatus {
            available: true,
            state: AppleState::Ready {
                locale: raw.locale.unwrap_or_else(|| "system".into()),
            },
        }
    } else {
        AppleStatus {
            available: false,
            state: AppleState::Unavailable {
                reason: raw
                    .reason
                    .unwrap_or_else(|| "Apple on-device speech recognition is unavailable".into()),
            },
        }
    }
}

/// Query on-device Apple speech availability for the current system locale.
pub fn status() -> AppleStatus {
    status_for_locale(None)
}

/// Query on-device Apple speech availability for an explicit locale (`None` = system locale).
pub fn status_for_locale(locale: Option<&str>) -> AppleStatus {
    status_from_raw(voice_apple::status(locale))
}

/// Whole-utterance / whole-clip runner backed by [`voice_apple`].
pub struct Apple {
    locale: Option<String>,
}

impl Apple {
    /// Create a runner for `locale` (`None` = current system locale).
    pub fn new(locale: Option<String>) -> Arc<Self> {
        Arc::new(Self { locale })
    }

    /// Query current on-device readiness for this runner's locale.
    pub fn status(&self) -> AppleStatus {
        status_for_locale(self.locale.as_deref())
    }

    /// Transcribe one 16 kHz mono f32 piece, bounding the wait to `timeout`.
    fn run_bounded(&self, pcm16k: &[f32], timeout: Duration) -> anyhow::Result<String> {
        let st = self.status();
        if let AppleState::Unavailable { reason } = st.state {
            anyhow::bail!("{reason}");
        }
        let pcm = pcm16k.to_vec();
        let locale = self.locale.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("voice-apple-stt".into())
            .spawn(move || {
                let res = voice_apple::transcribe_pcm(&pcm, MODEL_RATE, locale.as_deref())
                    .map(|t| t.text.trim().to_owned());
                let _ = tx.send(res);
            })?;
        match rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                anyhow::bail!("Apple SpeechAnalyzer gave no text in {timeout:?}")
            }
            Err(RecvTimeoutError::Disconnected) => {
                anyhow::bail!("Apple SpeechAnalyzer worker thread exited unexpectedly")
            }
        }
    }

    /// One piece (≤ [`crate::stt::PIECE`]) of a whole clip.
    pub fn transcribe_clip(&self, pcm16k: &[f32]) -> anyhow::Result<String> {
        let timeout = Duration::from_secs(120) + deadline_for(pcm16k.len()) * 2;
        self.run_bounded(pcm16k, timeout)
    }
}

impl Whole for Apple {
    fn ready(&self) -> bool {
        self.status().available
    }

    fn transcribe(&self, pcm16k: &[f32], deadline: Duration) -> anyhow::Result<String> {
        self.run_bounded(pcm16k, deadline)
    }
}

/// Active Apple whole-clip runner when `voice.stt_engine == apple`; `None` otherwise.
static CURRENT: LazyLock<RwLock<Option<Arc<Apple>>>> = LazyLock::new(|| RwLock::new(None));

/// Publish (or clear) the active Apple whole-clip runner.
pub(crate) fn set_current(engine: Option<Arc<Apple>>) {
    *CURRENT.write() = engine;
}

/// Active Apple whole-clip runner when `voice.stt_engine == apple`.
pub fn current() -> Option<Arc<Apple>> {
    CURRENT.read().clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mlx::{SttEngine, final_text};

    #[test]
    fn unavailable_status_maps_visible_reason_and_falls_back() {
        let raw = voice_apple::Status {
            available: false,
            locale: Some("fr_FR".into()),
            os_version: "macOS 15.4.0".into(),
            reason: Some(
                "Apple SpeechAnalyzer requires macOS 26 / iOS 26 or later (running macOS 15.4.0)"
                    .into(),
            ),
        };
        let st = status_from_raw(raw);
        assert!(!st.available);
        assert_eq!(
            st.state,
            AppleState::Unavailable {
                reason:
                    "Apple SpeechAnalyzer requires macOS 26 / iOS 26 or later (running macOS 15.4.0)"
                        .into()
            }
        );

        // Unsupported locale runner reports not ready and falls back to streaming text cleanly.
        let bad = Apple::new(Some("la".into()));
        assert!(!Whole::ready(&*bad));
        assert_eq!(
            final_text(Some(&*bad), &[0.0; 1600], "streaming fallback".into()),
            "streaming fallback"
        );
        let err = bad.transcribe_clip(&[0.0; 1600]).unwrap_err();
        assert!(!format!("{err:#}").is_empty());
    }

    #[test]
    fn ready_status_maps_locale() {
        let raw = voice_apple::Status {
            available: true,
            locale: Some("en_US".into()),
            os_version: "macOS 26.7.3".into(),
            reason: None,
        };
        let st = status_from_raw(raw);
        assert!(st.available);
        assert_eq!(
            st.state,
            AppleState::Ready {
                locale: "en_US".into()
            }
        );
    }

    #[test]
    fn default_stt_engine_matches_platform() {
        #[cfg(target_os = "ios")]
        assert_eq!(SttEngine::default(), SttEngine::Apple);
        #[cfg(not(target_os = "ios"))]
        assert_eq!(SttEngine::default(), SttEngine::Onnx);
    }
}
