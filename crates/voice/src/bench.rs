//! Shared local speech benchmark used by `t --bench-models` and the `voice_bench` /
//! `voice_bench_last` RPC methods.
//!
//! Measures the three local speech components — Pocket TTS (`tts`), streaming Nemotron STT
//! (`stt-stream`), and whole-utterance Parakeet TDT STT (`stt-utterance`) — each capped at
//! [`COMPONENT_TIMEOUT`], judges each component with pure [`verdict`] thresholds, formats the CLI
//! report with [`render`], and persists the latest run at `<data_dir>/voice/bench-last.json` via
//! [`BenchStore`].

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use models::accelerator::Accelerator;
use parking_lot::Mutex;
use platform::target::{Arch, Os};
use serde::{Deserialize, Serialize};

use crate::VoiceConfig;
use crate::mlx::{self, MlxState, SttEngine};
use crate::stt::{self, WINDOW};

/// Fixed sentence synthesized for TTS and transcribed for STT (~5 s spoken).
pub const SPEECH: &str =
    "The quick brown fox jumps over the lazy dog while the meeting notes are being transcribed.";

/// Maximum wall time allowed for any single component before it counts as `slow` (timed out).
pub const COMPONENT_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum real-time factor (wall time / audio duration) for [`VoiceBenchVerdict::Fast`].
pub const FAST_MAX_RTF: f64 = 0.5;

/// Maximum real-time factor for [`VoiceBenchVerdict::Ok`]; anything higher is `slow`.
pub const OK_MAX_RTF: f64 = 1.0;

/// Maximum time-to-first-audio (ms) for TTS to qualify as [`VoiceBenchVerdict::Fast`].
pub const TTS_FAST_TTFA_MS: u64 = 300;

/// Maximum time-to-first-text (ms) for streaming STT to qualify as [`VoiceBenchVerdict::Fast`].
pub const STT_STREAM_FAST_TTFA_MS: u64 = 500;

/// Exact `config.yaml` key for switching whole-utterance STT between ONNX and MLX (`voice.stt_engine`).
pub const STT_ENGINE_CONFIG_KEY: &str = "voice.stt_engine";

/// Desktop app settings route for speech model / cloud speech configuration
/// (`crates/desktop/ui/src/components/settings/categories/voice.tsx`, tab `dictation`).
pub const CLOUD_SETTINGS_ROUTE: &str = "/settings/dictation";

/// Model rate expected by both streaming and whole-utterance STT engines.
const STT_SAMPLE_RATE: u32 = 16_000;

/// Duration of the fallback silence clip (seconds) if TTS is unavailable when measuring STT alone.
const FALLBACK_CLIP_SECS: usize = 5;

/// Which speech component a benchmark row measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "kebab-case")]
pub enum VoiceBenchComponentId {
    /// Text-to-speech (Pocket TTS).
    Tts,
    /// Streaming speech-to-text (Nemotron).
    SttStream,
    /// Whole-utterance speech-to-text (Parakeet TDT, ONNX or MLX).
    SttUtterance,
}

impl VoiceBenchComponentId {
    /// All three speech components in canonical order.
    pub const ALL: [Self; 3] = [Self::Tts, Self::SttStream, Self::SttUtterance];

    /// Wire / CLI identifier (`"tts"`, `"stt-stream"`, `"stt-utterance"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tts => "tts",
            Self::SttStream => "stt-stream",
            Self::SttUtterance => "stt-utterance",
        }
    }

    /// Short human-readable label used in reports and summary lines.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tts => "TTS",
            Self::SttStream => "Streaming STT",
            Self::SttUtterance => "Whole-utterance STT",
        }
    }
}

/// Performance verdict for one speech component.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "kebab-case")]
pub enum VoiceBenchVerdict {
    /// RTF ≤ [`FAST_MAX_RTF`] and within the component's TTFA budget.
    Fast,
    /// Not `fast`, but RTF ≤ [`OK_MAX_RTF`] (keeps up with realtime).
    Ok,
    /// Slower than realtime (RTF > [`OK_MAX_RTF`]), timed out, or failed during inference.
    Slow,
    /// Model checkpoint or required runtime library is absent.
    Missing,
}

impl VoiceBenchVerdict {
    /// Lowercase label matching the wire encoding.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Ok => "ok",
            Self::Slow => "slow",
            Self::Missing => "missing",
        }
    }
}

/// Kind of switch recommended when a component is not `fast`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "kebab-case")]
pub enum VoiceBenchSwitchKind {
    /// Switch to the Apple-silicon MLX backend.
    Mlx,
    /// Switch to a smaller local model tier.
    SmallerTier,
    /// Configure a cloud speech provider in desktop Settings.
    Cloud,
}

/// Concrete recommendation for improving a non-fast component.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct VoiceBenchSwitch {
    /// Recommendation category.
    pub kind: VoiceBenchSwitchKind,
    /// Exact config key / setting instruction to act on.
    pub text: String,
    /// Target tier name when `kind` is [`VoiceBenchSwitchKind::SmallerTier`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tier: Option<String>,
    /// Desktop Settings route/anchor when `kind` is [`VoiceBenchSwitchKind::Cloud`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cloud_settings: Option<String>,
}

/// Benchmark result for one speech component.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct VoiceBenchComponent {
    /// Component identifier.
    pub id: VoiceBenchComponentId,
    /// Human-readable component label.
    pub label: String,
    /// Active model/backend tier measured.
    pub tier: String,
    /// Real-time factor (wall time ÷ audio duration); `null` when missing or timed out.
    pub rtf: Option<f64>,
    /// Time to first audio (TTS), time to first text (streaming STT), or whole-clip latency
    /// (whole-utterance STT) in milliseconds; `null` when missing or timed out.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub ttfa_ms: Option<u64>,
    /// Threshold verdict.
    pub verdict: VoiceBenchVerdict,
    /// Switch recommendation; `null` for `fast`, `missing`, and `ok` when no cheaper local fix exists.
    pub switch: Option<VoiceBenchSwitch>,
    /// Extra context: missing file/path details, timeout notice, or runtime note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub detail: Option<String>,
}

/// Machine metadata captured alongside a benchmark run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct VoiceBenchMachine {
    /// `models::accelerator::Accelerator::name` (`auto`, `cpu`, `webgpu`, `directml`, `cuda`).
    pub accelerator: String,
    /// Human-readable host platform label.
    pub label: String,
}

/// Aggregate verdict across all components in a benchmark run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct VoiceBenchSummary {
    /// `true` when every measured component is `fast` or `ok` (none `slow`, none `missing`).
    pub ok: bool,
    /// Same summary text printed on the CLI `verdict:` line.
    pub text: String,
}

/// Complete output of one speech benchmark run (stored and returned over RPC).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct VoiceBenchRun {
    /// Unix timestamp in milliseconds when the run finished.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at_ms: u64,
    /// Machine and accelerator description.
    pub machine: VoiceBenchMachine,
    /// Per-component benchmark results.
    pub components: Vec<VoiceBenchComponent>,
    /// Overall verdict and summary text.
    pub summary: VoiceBenchSummary,
}

/// Smaller local tier option available in config for a component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SmallerTier {
    /// Name of the smaller tier (populates [`VoiceBenchSwitch::tier`]).
    pub tier: String,
    /// Exact config key to set (e.g. `voice.stt_tier`).
    pub config_key: String,
}

/// Environment and capability facts [`verdict`] uses to produce a switch recommendation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentContext {
    /// Which component is being judged.
    pub id: VoiceBenchComponentId,
    /// Human-readable label (usually `id.label()`).
    pub label: String,
    /// Active tier/checkpoint identifier.
    pub tier: String,
    /// Whether the host is Apple silicon (`macos` + `aarch64`).
    pub apple_silicon: bool,
    /// Whether an MLX backend is available on this host for this component.
    pub mlx_available: bool,
    /// Whether the component currently runs on ONNX or CPU (rather than MLX/GPU).
    pub running_on_onnx_or_cpu: bool,
    /// Exact config key to change when recommending MLX (e.g. `voice.stt_engine`).
    pub mlx_config_key: Option<String>,
    /// Smaller local tier available in config, if any.
    pub smaller_tier: Option<SmallerTier>,
}

/// Raw measurement outcome returned by a [`VoiceBenchMeasurer`] before judgement.
#[derive(Clone, Debug, PartialEq)]
pub enum ComponentMeasurement {
    /// Component completed within [`COMPONENT_TIMEOUT`].
    Measured {
        /// Real-time factor (wall time ÷ audio duration).
        rtf: f64,
        /// Time to first audio / first text / whole-clip latency in ms.
        ttfa_ms: u64,
        /// Optional diagnostic note.
        detail: Option<String>,
    },
    /// Model weights or required runtime library are missing.
    Missing {
        /// What is missing and where it was expected.
        detail: String,
    },
    /// Measurement exceeded [`COMPONENT_TIMEOUT`] or failed to complete in time.
    TimedOut {
        /// Timeout / failure explanation.
        detail: String,
    },
}

/// Measurement backend separated from [`verdict`] so unit tests inject fakes without loading models.
pub trait VoiceBenchMeasurer {
    /// Host machine metadata (`models::accelerator` name + label).
    fn machine(&self) -> VoiceBenchMachine;
    /// Environment/capability context for `component`.
    fn context(&self, component: VoiceBenchComponentId) -> ComponentContext;
    /// Measure `component`, capped at [`COMPONENT_TIMEOUT`].
    fn measure(&self, component: VoiceBenchComponentId) -> ComponentMeasurement;
}

/// Pure judgement: classify one component's raw measurement against documented thresholds and
/// compute its switch recommendation.
pub fn verdict(ctx: &ComponentContext, measurement: ComponentMeasurement) -> VoiceBenchComponent {
    match measurement {
        ComponentMeasurement::Missing { detail } => VoiceBenchComponent {
            id: ctx.id,
            label: ctx.label.clone(),
            tier: ctx.tier.clone(),
            rtf: None,
            ttfa_ms: None,
            verdict: VoiceBenchVerdict::Missing,
            switch: None,
            detail: Some(detail),
        },
        ComponentMeasurement::TimedOut { detail } => VoiceBenchComponent {
            id: ctx.id,
            label: ctx.label.clone(),
            tier: ctx.tier.clone(),
            rtf: None,
            ttfa_ms: None,
            verdict: VoiceBenchVerdict::Slow,
            switch: Some(recommend_switch(ctx)),
            detail: Some(detail),
        },
        ComponentMeasurement::Measured {
            rtf,
            ttfa_ms,
            detail,
        } => {
            let v = classify(ctx.id, rtf, ttfa_ms);
            let switch = match v {
                VoiceBenchVerdict::Fast | VoiceBenchVerdict::Missing => None,
                VoiceBenchVerdict::Ok => recommend_local_switch(ctx),
                VoiceBenchVerdict::Slow => Some(recommend_switch(ctx)),
            };
            VoiceBenchComponent {
                id: ctx.id,
                label: ctx.label.clone(),
                tier: ctx.tier.clone(),
                rtf: rtf.is_finite().then_some(rtf),
                ttfa_ms: Some(ttfa_ms),
                verdict: v,
                switch,
                detail,
            }
        }
    }
}

/// Apply the documented RTF and TTFA thresholds to classify a completed measurement.
fn classify(id: VoiceBenchComponentId, rtf: f64, ttfa_ms: u64) -> VoiceBenchVerdict {
    if !rtf.is_finite() || rtf < 0.0 {
        return VoiceBenchVerdict::Slow;
    }
    let ttfa_fast = match id {
        VoiceBenchComponentId::Tts => ttfa_ms <= TTS_FAST_TTFA_MS,
        VoiceBenchComponentId::SttStream => ttfa_ms <= STT_STREAM_FAST_TTFA_MS,
        VoiceBenchComponentId::SttUtterance => true,
    };
    if rtf <= FAST_MAX_RTF && ttfa_fast {
        VoiceBenchVerdict::Fast
    } else if rtf <= OK_MAX_RTF {
        VoiceBenchVerdict::Ok
    } else {
        VoiceBenchVerdict::Slow
    }
}

/// Choose a cheaper local switch recommendation (`mlx` or `smaller-tier`), if available.
///
/// Used directly for `ok` components (never falls back to `cloud`) and as the local-first prefix
/// of [`recommend_switch`] for `slow` components.
fn recommend_local_switch(ctx: &ComponentContext) -> Option<VoiceBenchSwitch> {
    if ctx.apple_silicon && ctx.mlx_available && ctx.running_on_onnx_or_cpu {
        let key = ctx
            .mlx_config_key
            .as_deref()
            .unwrap_or(STT_ENGINE_CONFIG_KEY);
        return Some(VoiceBenchSwitch {
            kind: VoiceBenchSwitchKind::Mlx,
            text: format!("set {key} = \"mlx\""),
            tier: None,
            cloud_settings: None,
        });
    }
    if let Some(smaller) = &ctx.smaller_tier {
        return Some(VoiceBenchSwitch {
            kind: VoiceBenchSwitchKind::SmallerTier,
            text: format!("set {} = \"{}\"", smaller.config_key, smaller.tier),
            tier: Some(smaller.tier.clone()),
            cloud_settings: None,
        });
    }
    None
}

/// Choose the switch recommendation for a `slow` component:
/// (a) `mlx` on Apple silicon when MLX is available for that component and it runs on ONNX/CPU;
/// (b) `smaller-tier` when the config defines a smaller tier for it;
/// (c) `cloud` otherwise.
fn recommend_switch(ctx: &ComponentContext) -> VoiceBenchSwitch {
    recommend_local_switch(ctx).unwrap_or_else(|| VoiceBenchSwitch {
        kind: VoiceBenchSwitchKind::Cloud,
        text: format!("configure a cloud speech provider in Settings ({CLOUD_SETTINGS_ROUTE})"),
        tier: None,
        cloud_settings: Some(CLOUD_SETTINGS_ROUTE.to_owned()),
    })
}

/// Compute the aggregate summary across all benchmarked components.
pub fn summarize(components: &[VoiceBenchComponent]) -> VoiceBenchSummary {
    let mut problems = Vec::new();
    let mut missing = Vec::new();

    for c in components {
        match c.verdict {
            VoiceBenchVerdict::Fast | VoiceBenchVerdict::Ok => {}
            VoiceBenchVerdict::Slow => {
                let mut part = match (c.rtf, c.detail.as_deref()) {
                    (Some(rtf), _) => format!("{} too slow (RTF {:.2})", c.label, rtf),
                    (None, Some(detail)) => format!("{} too slow ({detail})", c.label),
                    (None, None) => format!("{} too slow", c.label),
                };
                if let Some(sw) = &c.switch {
                    part.push_str(&format!(" — switch: {}", sw.text));
                }
                problems.push(part);
            }
            VoiceBenchVerdict::Missing => {
                missing.push(c.label.as_str());
            }
        }
    }

    if problems.is_empty() && missing.is_empty() {
        return VoiceBenchSummary {
            ok: true,
            text: "realtime OK".to_owned(),
        };
    }

    if !missing.is_empty() {
        problems.push(format!("missing: {}", missing.join(", ")));
    }
    VoiceBenchSummary {
        ok: false,
        text: problems.join("; "),
    }
}

/// Format a [`VoiceBenchRun`] for CLI output: one line per component with RTF and TTFA, followed
/// by the `verdict:` line matching `run.summary.text`.
pub fn render(run: &VoiceBenchRun) -> String {
    let mut lines = Vec::with_capacity(run.components.len() + 1);
    for c in &run.components {
        let line = match (c.verdict, c.rtf, c.ttfa_ms) {
            (VoiceBenchVerdict::Missing, _, _) => {
                let why = c.detail.as_deref().unwrap_or("model or runtime absent");
                format!("{}: missing — {why}", c.id.as_str())
            }
            (v, Some(rtf), Some(ttfa_ms)) => {
                let base = format!(
                    "{} ({}): RTF {:.2}, TTFA {} ms — {}",
                    c.id.as_str(),
                    c.tier,
                    rtf,
                    ttfa_ms,
                    v.as_str()
                );
                match c.detail.as_deref() {
                    Some(d) => format!("{base} ({d})"),
                    None => base,
                }
            }
            (v, _, _) => {
                let why = c.detail.as_deref().unwrap_or("no timing recorded");
                format!("{} ({}): {} — {why}", c.id.as_str(), c.tier, v.as_str())
            }
        };
        lines.push(line);
    }
    lines.push(format!("verdict: {}", run.summary.text));
    lines.join("\n")
}

/// Run the speech benchmark through `measurer` for `components` (or all three when `None`).
pub fn run_with<M: VoiceBenchMeasurer>(
    measurer: &M,
    components: Option<&[VoiceBenchComponentId]>,
) -> VoiceBenchRun {
    let at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    run_with_at(measurer, components, at_ms)
}

/// Like [`run_with`], with an explicit timestamp for deterministic testing.
pub fn run_with_at<M: VoiceBenchMeasurer>(
    measurer: &M,
    components: Option<&[VoiceBenchComponentId]>,
    at_ms: u64,
) -> VoiceBenchRun {
    let list: &[VoiceBenchComponentId] = match components {
        Some(c) if !c.is_empty() => c,
        _ => &VoiceBenchComponentId::ALL,
    };
    let mut results = Vec::with_capacity(list.len());
    for &id in list {
        let ctx = measurer.context(id);
        let measured = measurer.measure(id);
        results.push(verdict(&ctx, measured));
    }
    let summary = summarize(&results);
    VoiceBenchRun {
        at_ms,
        machine: measurer.machine(),
        components: results,
        summary,
    }
}

/// Path to the persisted last benchmark run: `<data_dir>/voice/bench-last.json`.
pub fn store_path(data_dir: &Path) -> PathBuf {
    data_dir.join("voice").join("bench-last.json")
}

/// Persistent store for the latest [`VoiceBenchRun`] (`<data_dir>/voice/bench-last.json`).
#[derive(Clone, Debug)]
pub struct BenchStore {
    path: PathBuf,
}

impl BenchStore {
    /// Store rooted under `data_dir`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: store_path(data_dir),
        }
    }

    /// Backing JSON file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load the last stored benchmark run, or `Ok(None)` when none has been written yet or the
    /// stored file is corrupt.
    pub fn load(&self) -> anyhow::Result<Option<VoiceBenchRun>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(run) => Ok(Some(run)),
                Err(e) => {
                    tracing::warn!(
                        path = %self.path.display(),
                        "voice bench: corrupt bench-last.json, ignoring: {e}"
                    );
                    Ok(None)
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Atomically replace the stored benchmark run on disk.
    pub fn save(&self, run: &VoiceBenchRun) -> anyhow::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(run)?;
        platform::files::write_atomic(&self.path, &bytes)?;
        Ok(())
    }
}

/// Production [`VoiceBenchMeasurer`] using the local checkpoints and runtimes under `data_dir`.
pub struct LocalMeasurer {
    data_dir: PathBuf,
    voice_cfg: VoiceConfig,
    accelerator: Accelerator,
    /// Cached 16 kHz mono speech clip of [`SPEECH`] shared between TTS and STT measurements.
    clip_16k: Mutex<Option<Vec<f32>>>,
}

impl LocalMeasurer {
    /// Build a measurer for `data_dir` using `voice_cfg` and `accelerator`.
    pub fn new(data_dir: PathBuf, voice_cfg: VoiceConfig, accelerator: Accelerator) -> Self {
        Self {
            data_dir,
            voice_cfg,
            accelerator,
            clip_16k: Mutex::new(None),
        }
    }

    /// Build a measurer using the process-wide [`models::accelerator::get`] setting.
    pub fn from_process(data_dir: PathBuf, voice_cfg: VoiceConfig) -> Self {
        Self::new(data_dir, voice_cfg, models::accelerator::get())
    }

    /// Pre-populate the 16 kHz speech clip (e.g. when `t --bench-models` already synthesized it).
    pub fn with_clip_16k(self, clip: Vec<f32>) -> Self {
        *self.clip_16k.lock() = Some(clip);
        self
    }

    fn tts_dir(&self) -> PathBuf {
        self.voice_cfg
            .model_dir
            .clone()
            .unwrap_or_else(|| self.data_dir.join("models").join(crate::TTS_MODEL_SUBDIR))
    }

    fn stt_stream_dir(&self) -> PathBuf {
        self.voice_cfg
            .dictation_model_dir
            .clone()
            .unwrap_or_else(|| {
                self.data_dir
                    .join("models")
                    .join(crate::STREAMING_MODEL_SUBDIR)
            })
    }

    fn stt_utterance_dir(&self) -> PathBuf {
        self.voice_cfg
            .stt_model_dir
            .clone()
            .unwrap_or_else(|| self.data_dir.join("models").join(crate::TDT_MODEL_SUBDIR))
    }

    fn is_apple_silicon() -> bool {
        platform::target::OS == Os::Macos && platform::target::ARCH == Arch::Aarch64
    }

    fn using_mlx_for_utterance(&self) -> bool {
        let engine = if self.voice_cfg.stt_engine == SttEngine::Mlx {
            SttEngine::Mlx
        } else {
            mlx::selected()
        };
        engine == SttEngine::Mlx && mlx::compiled() && mlx::downloaded(&self.data_dir)
    }

    fn speech_clip_16k(&self) -> (Vec<f32>, bool) {
        if let Some(cached) = self.clip_16k.lock().clone() {
            return (cached, true);
        }
        let tts_dir = self.tts_dir();
        if tts_dir.join("config.json").is_file()
            && let Ok(pcm) = stt::speech_sample(&tts_dir, &self.voice_cfg.voice, SPEECH)
            && !pcm.is_empty()
        {
            *self.clip_16k.lock() = Some(pcm.clone());
            return (pcm, true);
        }
        (
            vec![0.0f32; STT_SAMPLE_RATE as usize * FALLBACK_CLIP_SECS],
            false,
        )
    }

    fn measure_tts(&self) -> ComponentMeasurement {
        use ptts::synth::SpeechOptions;

        let dir = self.tts_dir();
        if !dir.is_dir() || !dir.join("config.json").is_file() {
            return ComponentMeasurement::Missing {
                detail: format!("Pocket TTS checkpoint missing at {}", dir.display()),
            };
        }
        let cp = match crate::model::locate(&dir) {
            Ok(cp) => cp,
            Err(e) => {
                return ComponentMeasurement::Missing {
                    detail: format!("Pocket TTS checkpoint invalid at {}: {e:#}", dir.display()),
                };
            }
        };
        let voice_name = if cp.voices.iter().any(|(n, _)| n == &self.voice_cfg.voice) {
            self.voice_cfg.voice.clone()
        } else if let Some((first, _)) = cp.voices.first() {
            first.clone()
        } else {
            self.voice_cfg.voice.clone()
        };
        let synth = match crate::model::load(&cp) {
            Ok(s) => s,
            Err(e) => {
                return ComponentMeasurement::TimedOut {
                    detail: format!("Pocket TTS load failed: {e:#}"),
                };
            }
        };
        let t0 = Instant::now();
        let stream = match synth.stream_with(SPEECH, &SpeechOptions::default().voice(&voice_name)) {
            Ok(s) => s,
            Err(e) => {
                return ComponentMeasurement::TimedOut {
                    detail: format!("Pocket TTS synthesis failed: {e}"),
                };
            }
        };
        let mut ttfa_ms: Option<u64> = None;
        let mut pcm24k = Vec::new();
        for chunk in stream {
            if t0.elapsed() > COMPONENT_TIMEOUT {
                return ComponentMeasurement::TimedOut {
                    detail: format!("timed out after {} s", COMPONENT_TIMEOUT.as_secs()),
                };
            }
            match chunk {
                Ok(samples) => {
                    if !samples.is_empty() && ttfa_ms.is_none() {
                        ttfa_ms = Some(t0.elapsed().as_millis() as u64);
                    }
                    pcm24k.extend_from_slice(&samples);
                }
                Err(e) => {
                    return ComponentMeasurement::TimedOut {
                        detail: format!("Pocket TTS stream failed: {e}"),
                    };
                }
            }
        }
        let wall_secs = t0.elapsed().as_secs_f64();
        let audio_secs = pcm24k.len() as f64 / f64::from(crate::speak::SAMPLE_RATE);
        if audio_secs <= 0.0 {
            return ComponentMeasurement::TimedOut {
                detail: "Pocket TTS produced no audio".to_owned(),
            };
        }
        if let Ok(pcm16k) = stt::resample(pcm24k, crate::speak::SAMPLE_RATE, STT_SAMPLE_RATE) {
            *self.clip_16k.lock() = Some(pcm16k);
        }
        ComponentMeasurement::Measured {
            rtf: wall_secs / audio_secs,
            ttfa_ms: ttfa_ms.unwrap_or_else(|| t0.elapsed().as_millis() as u64),
            detail: None,
        }
    }

    fn measure_stt_stream(&self) -> ComponentMeasurement {
        if let Err(e) = models::onnx::ort_lib(&self.data_dir) {
            return ComponentMeasurement::Missing {
                detail: format!("ONNX Runtime missing: {e}"),
            };
        }
        let dir = self.stt_stream_dir();
        if !dir.is_dir() {
            return ComponentMeasurement::Missing {
                detail: format!("streaming STT checkpoint missing at {}", dir.display()),
            };
        }
        let mut stream = match stt::Stream::open(&dir, &self.data_dir) {
            Ok(s) => s,
            Err(e) => {
                return ComponentMeasurement::TimedOut {
                    detail: format!("streaming STT load failed: {e:#}"),
                };
            }
        };
        let (mut clip, real_speech) = self.speech_clip_16k();
        let rem = clip.len() % WINDOW;
        if rem != 0 {
            clip.resize(clip.len() + (WINDOW - rem), 0.0);
        }
        let audio_secs = clip.len() as f64 / f64::from(STT_SAMPLE_RATE);
        if audio_secs <= 0.0 {
            return ComponentMeasurement::TimedOut {
                detail: "empty speech clip".to_owned(),
            };
        }
        let t0 = Instant::now();
        let mut first_text_ms: Option<u64> = None;
        for win in clip.as_chunks::<WINDOW>().0 {
            if t0.elapsed() > COMPONENT_TIMEOUT {
                return ComponentMeasurement::TimedOut {
                    detail: format!("timed out after {} s", COMPONENT_TIMEOUT.as_secs()),
                };
            }
            match stream.feed(win) {
                Ok(piece) => {
                    if first_text_ms.is_none() && !piece.trim().is_empty() {
                        first_text_ms = Some(t0.elapsed().as_millis() as u64);
                    }
                }
                Err(e) => {
                    return ComponentMeasurement::TimedOut {
                        detail: format!("streaming STT failed: {e:#}"),
                    };
                }
            }
        }
        let wall = t0.elapsed();
        let detail = (!real_speech).then(|| "measured on fallback silence clip".to_owned());
        ComponentMeasurement::Measured {
            rtf: wall.as_secs_f64() / audio_secs,
            ttfa_ms: first_text_ms.unwrap_or(wall.as_millis() as u64),
            detail,
        }
    }

    fn measure_stt_utterance(&self) -> ComponentMeasurement {
        if self.using_mlx_for_utterance() {
            let (clip, real_speech) = self.speech_clip_16k();
            let audio_secs = clip.len() as f64 / f64::from(STT_SAMPLE_RATE);
            if audio_secs <= 0.0 {
                return ComponentMeasurement::TimedOut {
                    detail: "empty speech clip".to_owned(),
                };
            }
            let detail = (!real_speech).then(|| "measured on fallback silence clip".to_owned());
            let engine = mlx::Mlx::new(&self.data_dir, Duration::ZERO);
            // Warm once so the measurement reflects steady-state transcription rather than weight load.
            let _ = engine.transcribe_clip(&[0.0f32; STT_SAMPLE_RATE as usize]);
            let t0 = Instant::now();
            return match engine.transcribe_clip(&clip) {
                Ok(_) => {
                    let wall = t0.elapsed();
                    ComponentMeasurement::Measured {
                        rtf: wall.as_secs_f64() / audio_secs,
                        ttfa_ms: wall.as_millis() as u64,
                        detail,
                    }
                }
                Err(e) => ComponentMeasurement::TimedOut {
                    detail: format!("MLX whole-utterance STT failed: {e:#}"),
                },
            };
        }

        if let Err(e) = models::onnx::ort_lib(&self.data_dir) {
            return ComponentMeasurement::Missing {
                detail: format!("ONNX Runtime missing: {e}"),
            };
        }
        let dir = self.stt_utterance_dir();
        if !dir.is_dir() {
            return ComponentMeasurement::Missing {
                detail: format!(
                    "whole-utterance STT checkpoint missing at {}",
                    dir.display()
                ),
            };
        }
        let engine = match stt::Engine::load(&dir, &self.data_dir) {
            Ok(e) => e,
            Err(e) => {
                return ComponentMeasurement::TimedOut {
                    detail: format!("whole-utterance STT load failed: {e:#}"),
                };
            }
        };
        let (clip, real_speech) = self.speech_clip_16k();
        let audio_secs = clip.len() as f64 / f64::from(STT_SAMPLE_RATE);
        if audio_secs <= 0.0 {
            return ComponentMeasurement::TimedOut {
                detail: "empty speech clip".to_owned(),
            };
        }
        let detail = (!real_speech).then(|| "measured on fallback silence clip".to_owned());
        let t0 = Instant::now();
        match engine.transcribe(&clip, false) {
            Ok(_) => {
                let wall = t0.elapsed();
                ComponentMeasurement::Measured {
                    rtf: wall.as_secs_f64() / audio_secs,
                    ttfa_ms: wall.as_millis() as u64,
                    detail,
                }
            }
            Err(e) => ComponentMeasurement::TimedOut {
                detail: format!("whole-utterance STT failed: {e:#}"),
            },
        }
    }

    fn run_capped(&self, component: VoiceBenchComponentId) -> ComponentMeasurement {
        let data_dir = self.data_dir.clone();
        let voice_cfg = self.voice_cfg.clone();
        let accelerator = self.accelerator;
        let cached = self.clip_16k.lock().clone();
        let (outcome, clip) = run_capped_with(component, COMPONENT_TIMEOUT, move || {
            let m = LocalMeasurer {
                data_dir,
                voice_cfg,
                accelerator,
                clip_16k: Mutex::new(cached),
            };
            let outcome = match component {
                VoiceBenchComponentId::Tts => m.measure_tts(),
                VoiceBenchComponentId::SttStream => m.measure_stt_stream(),
                VoiceBenchComponentId::SttUtterance => m.measure_stt_utterance(),
            };
            let clip = m.clip_16k.into_inner();
            (outcome, clip)
        });
        if let Some(pcm) = clip {
            *self.clip_16k.lock() = Some(pcm);
        }
        outcome
    }
}

/// Run `work` on a dedicated OS thread with a hard `timeout` cap.
fn run_capped_with<F>(
    component: VoiceBenchComponentId,
    timeout: Duration,
    work: F,
) -> (ComponentMeasurement, Option<Vec<f32>>)
where
    F: FnOnce() -> (ComponentMeasurement, Option<Vec<f32>>) + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let spawn = std::thread::Builder::new()
        .name(format!("voice-bench-{}", component.as_str()))
        .spawn(move || {
            let _ = tx.send(work());
        });
    if let Err(e) = spawn {
        return (
            ComponentMeasurement::TimedOut {
                detail: format!("failed to spawn benchmark worker: {e}"),
            },
            None,
        );
    }
    match rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(RecvTimeoutError::Timeout) => {
            let detail = if timeout.as_secs() > 0 {
                format!("timed out after {} s", timeout.as_secs())
            } else {
                format!("timed out after {} ms", timeout.as_millis())
            };
            (ComponentMeasurement::TimedOut { detail }, None)
        }
        Err(RecvTimeoutError::Disconnected) => (
            ComponentMeasurement::TimedOut {
                detail: "benchmark worker panicked".to_owned(),
            },
            None,
        ),
    }
}

impl VoiceBenchMeasurer for LocalMeasurer {
    fn machine(&self) -> VoiceBenchMachine {
        let triple = platform::target::target_triple();
        let label = if Self::is_apple_silicon() {
            format!("{triple} (Apple silicon)")
        } else {
            triple.to_owned()
        };
        VoiceBenchMachine {
            accelerator: self.accelerator.name().to_owned(),
            label,
        }
    }

    fn context(&self, component: VoiceBenchComponentId) -> ComponentContext {
        let apple_silicon = Self::is_apple_silicon();
        match component {
            VoiceBenchComponentId::Tts => ComponentContext {
                id: component,
                label: component.label().to_owned(),
                tier: crate::TTS_MODEL_SUBDIR.to_owned(),
                apple_silicon,
                mlx_available: false,
                running_on_onnx_or_cpu: platform::target::OS != Os::Macos,
                mlx_config_key: None,
                smaller_tier: None,
            },
            VoiceBenchComponentId::SttStream => ComponentContext {
                id: component,
                label: component.label().to_owned(),
                tier: crate::STREAMING_MODEL_SUBDIR.to_owned(),
                apple_silicon,
                mlx_available: false,
                running_on_onnx_or_cpu: true,
                mlx_config_key: None,
                smaller_tier: None,
            },
            VoiceBenchComponentId::SttUtterance => {
                let using_mlx = self.using_mlx_for_utterance();
                let mlx_available = mlx::compiled()
                    && !matches!(mlx::state(&self.data_dir), MlxState::Unavailable { .. });
                let tier = if using_mlx {
                    mlx::MLX_MODEL_SUBDIR.to_owned()
                } else {
                    crate::TDT_MODEL_SUBDIR.to_owned()
                };
                ComponentContext {
                    id: component,
                    label: component.label().to_owned(),
                    tier,
                    apple_silicon,
                    mlx_available,
                    running_on_onnx_or_cpu: !using_mlx,
                    mlx_config_key: Some(STT_ENGINE_CONFIG_KEY.to_owned()),
                    smaller_tier: None,
                }
            }
        }
    }

    fn measure(&self, component: VoiceBenchComponentId) -> ComponentMeasurement {
        self.run_capped(component)
    }
}

/// Convenience helper: run [`LocalMeasurer`] against `data_dir` and return the judged run.
pub fn run_local(
    data_dir: &Path,
    voice_cfg: &VoiceConfig,
    accelerator: Accelerator,
    components: Option<&[VoiceBenchComponentId]>,
) -> VoiceBenchRun {
    let measurer = LocalMeasurer::new(data_dir.to_owned(), voice_cfg.clone(), accelerator);
    run_with(&measurer, components)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(id: VoiceBenchComponentId) -> ComponentContext {
        ComponentContext {
            id,
            label: id.label().to_owned(),
            tier: match id {
                VoiceBenchComponentId::Tts => crate::TTS_MODEL_SUBDIR.to_owned(),
                VoiceBenchComponentId::SttStream => crate::STREAMING_MODEL_SUBDIR.to_owned(),
                VoiceBenchComponentId::SttUtterance => crate::TDT_MODEL_SUBDIR.to_owned(),
            },
            apple_silicon: false,
            mlx_available: false,
            running_on_onnx_or_cpu: true,
            mlx_config_key: None,
            smaller_tier: None,
        }
    }

    #[test]
    fn verdict_all_fast() {
        let components = vec![
            verdict(
                &ctx(VoiceBenchComponentId::Tts),
                ComponentMeasurement::Measured {
                    rtf: 0.18,
                    ttfa_ms: 120,
                    detail: None,
                },
            ),
            verdict(
                &ctx(VoiceBenchComponentId::SttStream),
                ComponentMeasurement::Measured {
                    rtf: 0.35,
                    ttfa_ms: 280,
                    detail: None,
                },
            ),
            verdict(
                &ctx(VoiceBenchComponentId::SttUtterance),
                ComponentMeasurement::Measured {
                    rtf: 0.42,
                    ttfa_ms: 2100,
                    detail: None,
                },
            ),
        ];

        for c in &components {
            assert_eq!(c.verdict, VoiceBenchVerdict::Fast, "{c:?}");
            assert!(c.switch.is_none(), "fast must have null switch: {c:?}");
        }
        let summary = summarize(&components);
        assert!(summary.ok);
        assert_eq!(summary.text, "realtime OK");
    }

    #[test]
    fn verdict_tts_slow_on_apple_silicon_with_mlx_available_recommends_mlx() {
        let mut tts_ctx = ctx(VoiceBenchComponentId::Tts);
        tts_ctx.apple_silicon = true;
        tts_ctx.mlx_available = true;
        tts_ctx.running_on_onnx_or_cpu = true;
        tts_ctx.mlx_config_key = Some(STT_ENGINE_CONFIG_KEY.to_owned());

        let c = verdict(
            &tts_ctx,
            ComponentMeasurement::Measured {
                rtf: 1.4,
                ttfa_ms: 650,
                detail: None,
            },
        );
        assert_eq!(c.verdict, VoiceBenchVerdict::Slow);
        let sw = c.switch.as_ref().expect("slow must recommend switch");
        assert_eq!(sw.kind, VoiceBenchSwitchKind::Mlx);
        assert_eq!(sw.text, format!("set {STT_ENGINE_CONFIG_KEY} = \"mlx\""));
        assert!(sw.tier.is_none());
        assert!(sw.cloud_settings.is_none());

        let summary = summarize(&[c]);
        assert!(!summary.ok);
        assert!(
            summary.text.contains("TTS too slow (RTF 1.40)"),
            "{}",
            summary.text
        );
        assert!(
            summary
                .text
                .contains(&format!("switch: set {STT_ENGINE_CONFIG_KEY} = \"mlx\"")),
            "{}",
            summary.text
        );
    }

    #[test]
    fn verdict_stt_utterance_slow_on_apple_silicon_onnx_recommends_voice_stt_engine_mlx() {
        let mut stt_ctx = ctx(VoiceBenchComponentId::SttUtterance);
        stt_ctx.apple_silicon = true;
        stt_ctx.mlx_available = true;
        stt_ctx.running_on_onnx_or_cpu = true;
        stt_ctx.mlx_config_key = Some(STT_ENGINE_CONFIG_KEY.to_owned());

        let c = verdict(
            &stt_ctx,
            ComponentMeasurement::Measured {
                rtf: 1.25,
                ttfa_ms: 6250,
                detail: None,
            },
        );
        assert_eq!(c.verdict, VoiceBenchVerdict::Slow);
        let sw = c.switch.as_ref().expect("switch");
        assert_eq!(sw.kind, VoiceBenchSwitchKind::Mlx);
        assert_eq!(sw.text, "set voice.stt_engine = \"mlx\"");
    }

    #[test]
    fn verdict_stt_slow_no_mlx_with_smaller_tier_recommends_smaller_tier() {
        let mut stt_ctx = ctx(VoiceBenchComponentId::SttStream);
        stt_ctx.apple_silicon = false;
        stt_ctx.mlx_available = false;
        stt_ctx.smaller_tier = Some(SmallerTier {
            tier: "small".to_owned(),
            config_key: "voice.dictation_model_dir".to_owned(),
        });

        let c = verdict(
            &stt_ctx,
            ComponentMeasurement::Measured {
                rtf: 1.3,
                ttfa_ms: 820,
                detail: None,
            },
        );
        assert_eq!(c.verdict, VoiceBenchVerdict::Slow);
        let sw = c.switch.as_ref().expect("smaller-tier switch");
        assert_eq!(sw.kind, VoiceBenchSwitchKind::SmallerTier);
        assert_eq!(sw.tier.as_deref(), Some("small"));
        assert_eq!(sw.text, "set voice.dictation_model_dir = \"small\"");
        assert!(sw.cloud_settings.is_none());

        let summary = summarize(&[c]);
        assert!(!summary.ok);
        assert!(
            summary
                .text
                .contains("Streaming STT too slow (RTF 1.30) — switch: set voice.dictation_model_dir = \"small\""),
            "{}",
            summary.text
        );
    }

    #[test]
    fn verdict_nothing_local_possible_recommends_cloud() {
        let mut c_ctx = ctx(VoiceBenchComponentId::SttUtterance);
        c_ctx.apple_silicon = false;
        c_ctx.mlx_available = false;
        c_ctx.smaller_tier = None;

        let c = verdict(
            &c_ctx,
            ComponentMeasurement::Measured {
                rtf: 1.6,
                ttfa_ms: 8000,
                detail: None,
            },
        );
        assert_eq!(c.verdict, VoiceBenchVerdict::Slow);
        let sw = c.switch.as_ref().expect("cloud switch");
        assert_eq!(sw.kind, VoiceBenchSwitchKind::Cloud);
        assert_eq!(sw.cloud_settings.as_deref(), Some(CLOUD_SETTINGS_ROUTE));
        assert!(sw.text.contains(CLOUD_SETTINGS_ROUTE), "{}", sw.text);

        let summary = summarize(&[c]);
        assert!(!summary.ok);
        assert!(
            summary.text.contains(CLOUD_SETTINGS_ROUTE),
            "{}",
            summary.text
        );
    }

    #[test]
    fn verdict_missing_component_has_null_timings_and_null_switch() {
        let detail = "Pocket TTS checkpoint missing at /data/models/pocket-tts-en-2026-10";
        let c = verdict(
            &ctx(VoiceBenchComponentId::Tts),
            ComponentMeasurement::Missing {
                detail: detail.to_owned(),
            },
        );
        assert_eq!(c.verdict, VoiceBenchVerdict::Missing);
        assert!(c.rtf.is_none());
        assert!(c.ttfa_ms.is_none());
        assert!(c.switch.is_none());
        assert_eq!(c.detail.as_deref(), Some(detail));

        let summary = summarize(&[c]);
        assert!(!summary.ok);
        assert_eq!(summary.text, "missing: TTS");
    }

    #[test]
    fn verdict_timed_out_component_is_slow_with_detail_and_switch() {
        let mut stt_ctx = ctx(VoiceBenchComponentId::SttStream);
        stt_ctx.apple_silicon = false;
        stt_ctx.mlx_available = false;

        let c = verdict(
            &stt_ctx,
            ComponentMeasurement::TimedOut {
                detail: "timed out after 30 s".to_owned(),
            },
        );
        assert_eq!(c.verdict, VoiceBenchVerdict::Slow);
        assert!(c.rtf.is_none());
        assert!(c.ttfa_ms.is_none());
        assert_eq!(c.detail.as_deref(), Some("timed out after 30 s"));
        let sw = c.switch.as_ref().expect("timeout must suggest switch");
        assert_eq!(sw.kind, VoiceBenchSwitchKind::Cloud);

        let summary = summarize(&[c]);
        assert!(!summary.ok);
        assert!(
            summary
                .text
                .contains("Streaming STT too slow (timed out after 30 s)"),
            "{}",
            summary.text
        );
    }

    #[test]
    fn verdict_ok_when_ttfa_exceeds_fast_budget_but_rtf_within_realtime() {
        // TTS RTF 0.35 <= 0.5, but TTFA 420 ms > 300 ms -> Ok (not Fast), summary still ok.
        let c = verdict(
            &ctx(VoiceBenchComponentId::Tts),
            ComponentMeasurement::Measured {
                rtf: 0.35,
                ttfa_ms: 420,
                detail: None,
            },
        );
        assert_eq!(c.verdict, VoiceBenchVerdict::Ok);
        assert!(c.switch.is_none());
        let summary = summarize(&[c]);
        assert!(summary.ok);
        assert_eq!(summary.text, "realtime OK");
    }

    #[test]
    fn render_prints_per_component_rtf_ttfa_and_verdict_line() {
        let mut tts_ctx = ctx(VoiceBenchComponentId::Tts);
        tts_ctx.apple_silicon = true;
        tts_ctx.mlx_available = true;
        tts_ctx.mlx_config_key = Some(STT_ENGINE_CONFIG_KEY.to_owned());

        let components = vec![
            verdict(
                &tts_ctx,
                ComponentMeasurement::Measured {
                    rtf: 1.4,
                    ttfa_ms: 610,
                    detail: None,
                },
            ),
            verdict(
                &ctx(VoiceBenchComponentId::SttStream),
                ComponentMeasurement::Measured {
                    rtf: 0.25,
                    ttfa_ms: 190,
                    detail: None,
                },
            ),
            verdict(
                &ctx(VoiceBenchComponentId::SttUtterance),
                ComponentMeasurement::Missing {
                    detail: "no checkpoint at /tmp/parakeet-tdt".to_owned(),
                },
            ),
        ];
        let summary = summarize(&components);
        let run = VoiceBenchRun {
            at_ms: 1_765_000_000_000,
            machine: VoiceBenchMachine {
                accelerator: "auto".to_owned(),
                label: "aarch64-apple-darwin (Apple silicon)".to_owned(),
            },
            components,
            summary,
        };

        let out = render(&run);
        assert!(
            out.contains("tts (pocket-tts-en-2026-10): RTF 1.40, TTFA 610 ms — slow"),
            "{out}"
        );
        assert!(
            out.contains("stt-stream (nemotron-streaming-en): RTF 0.25, TTFA 190 ms — fast"),
            "{out}"
        );
        assert!(
            out.contains("stt-utterance: missing — no checkpoint at /tmp/parakeet-tdt"),
            "{out}"
        );
        let last = out.lines().last().expect("verdict line");
        assert_eq!(last, format!("verdict: {}", run.summary.text));
    }

    #[test]
    fn store_round_trips_and_returns_none_before_first_write() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BenchStore::new(tmp.path());
        assert_eq!(
            store.path(),
            tmp.path().join("voice").join("bench-last.json")
        );
        assert!(store.load().unwrap().is_none());

        let run = VoiceBenchRun {
            at_ms: 123_456,
            machine: VoiceBenchMachine {
                accelerator: "cpu".to_owned(),
                label: "x86_64-unknown-linux-gnu".to_owned(),
            },
            components: vec![verdict(
                &ctx(VoiceBenchComponentId::Tts),
                ComponentMeasurement::Measured {
                    rtf: 0.2,
                    ttfa_ms: 90,
                    detail: None,
                },
            )],
            summary: VoiceBenchSummary {
                ok: true,
                text: "realtime OK".to_owned(),
            },
        };
        store.save(&run).unwrap();
        assert_eq!(BenchStore::new(tmp.path()).load().unwrap(), Some(run));
    }

    #[test]
    fn verdict_threshold_boundaries_fast_ok_slow() {
        // TTS: fast iff RTF <= 0.5 and TTFA <= 300 ms; ok iff RTF <= 1.0; slow otherwise.
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::Tts),
                ComponentMeasurement::Measured {
                    rtf: 0.50,
                    ttfa_ms: 300,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Fast
        );
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::Tts),
                ComponentMeasurement::Measured {
                    rtf: 0.50,
                    ttfa_ms: 301,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Ok
        );
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::Tts),
                ComponentMeasurement::Measured {
                    rtf: 1.00,
                    ttfa_ms: 150,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Ok
        );
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::Tts),
                ComponentMeasurement::Measured {
                    rtf: 1.01,
                    ttfa_ms: 150,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Slow
        );

        // Streaming STT: fast iff RTF <= 0.5 and TTFA <= 500 ms.
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::SttStream),
                ComponentMeasurement::Measured {
                    rtf: 0.50,
                    ttfa_ms: 500,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Fast
        );
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::SttStream),
                ComponentMeasurement::Measured {
                    rtf: 0.50,
                    ttfa_ms: 501,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Ok
        );
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::SttStream),
                ComponentMeasurement::Measured {
                    rtf: 0.75,
                    ttfa_ms: 250,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Ok
        );
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::SttStream),
                ComponentMeasurement::Measured {
                    rtf: 1.10,
                    ttfa_ms: 250,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Slow
        );

        // Whole-utterance STT: no TTFA fast cap, RTF <= 0.5 -> Fast, <= 1.0 -> Ok, > 1.0 -> Slow.
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::SttUtterance),
                ComponentMeasurement::Measured {
                    rtf: 0.50,
                    ttfa_ms: 2500,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Fast
        );
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::SttUtterance),
                ComponentMeasurement::Measured {
                    rtf: 0.99,
                    ttfa_ms: 4950,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Ok
        );
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::SttUtterance),
                ComponentMeasurement::Measured {
                    rtf: 1.01,
                    ttfa_ms: 5050,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Slow
        );
    }

    #[test]
    fn voice_bench_run_serializes_to_camel_case_wire_contract() {
        struct Fake;
        impl VoiceBenchMeasurer for Fake {
            fn machine(&self) -> VoiceBenchMachine {
                VoiceBenchMachine {
                    accelerator: "auto".to_owned(),
                    label: "aarch64-apple-darwin (Apple silicon)".to_owned(),
                }
            }
            fn context(&self, component: VoiceBenchComponentId) -> ComponentContext {
                let mut c = ctx(component);
                match component {
                    VoiceBenchComponentId::Tts => {}
                    VoiceBenchComponentId::SttStream => {
                        c.smaller_tier = Some(SmallerTier {
                            tier: "small".to_owned(),
                            config_key: "voice.dictation_model_dir".to_owned(),
                        });
                    }
                    VoiceBenchComponentId::SttUtterance => {
                        c.apple_silicon = true;
                        c.mlx_available = true;
                        c.running_on_onnx_or_cpu = true;
                        c.mlx_config_key = Some(STT_ENGINE_CONFIG_KEY.to_owned());
                    }
                }
                c
            }
            fn measure(&self, component: VoiceBenchComponentId) -> ComponentMeasurement {
                match component {
                    VoiceBenchComponentId::Tts => ComponentMeasurement::Measured {
                        rtf: 0.2,
                        ttfa_ms: 110,
                        detail: None,
                    },
                    VoiceBenchComponentId::SttStream => ComponentMeasurement::Measured {
                        rtf: 0.8,
                        ttfa_ms: 600,
                        detail: None,
                    },
                    VoiceBenchComponentId::SttUtterance => ComponentMeasurement::Measured {
                        rtf: 1.5,
                        ttfa_ms: 7500,
                        detail: Some("cpu fallback".to_owned()),
                    },
                }
            }
        }

        let run = run_with_at(&Fake, None, 1_765_070_000_000);
        let v = serde_json::to_value(&run).expect("serialize VoiceBenchRun");
        let root = v.as_object().expect("root object");

        // Exact top-level camelCase keys.
        assert_eq!(root["atMs"], 1_765_070_000_000u64);
        assert!(!root.contains_key("at_ms"));
        assert_eq!(root["machine"]["accelerator"], "auto");
        assert_eq!(
            root["machine"]["label"],
            "aarch64-apple-darwin (Apple silicon)"
        );
        assert_eq!(root["summary"]["ok"], false);
        assert_eq!(
            root["summary"]["text"],
            "Whole-utterance STT too slow (RTF 1.50) — switch: set voice.stt_engine = \"mlx\""
        );

        let comps = root["components"].as_array().expect("components");
        assert_eq!(comps.len(), 3);

        // tts: fast, null switch, omitted detail.
        let tts = comps[0].as_object().unwrap();
        assert_eq!(tts["id"], "tts");
        assert_eq!(tts["label"], "TTS");
        assert_eq!(tts["tier"], crate::TTS_MODEL_SUBDIR);
        assert_eq!(tts["rtf"], 0.2);
        assert_eq!(tts["ttfaMs"], 110);
        assert!(!tts.contains_key("ttfa_ms"));
        assert_eq!(tts["verdict"], "fast");
        assert!(tts["switch"].is_null());
        assert!(!tts.contains_key("detail"));

        // stt-stream: ok, smaller-tier switch with `tier` present and `cloudSettings` omitted.
        let stream = comps[1].as_object().unwrap();
        assert_eq!(stream["id"], "stt-stream");
        assert_eq!(stream["verdict"], "ok");
        assert_eq!(stream["ttfaMs"], 600);
        let sw_stream = stream["switch"].as_object().unwrap();
        assert_eq!(sw_stream["kind"], "smaller-tier");
        assert_eq!(sw_stream["tier"], "small");
        assert_eq!(
            sw_stream["text"],
            "set voice.dictation_model_dir = \"small\""
        );
        assert!(!sw_stream.contains_key("cloudSettings"));
        assert!(!sw_stream.contains_key("cloud_settings"));

        // stt-utterance: slow, mlx switch with exact config key, detail present.
        let utt = comps[2].as_object().unwrap();
        assert_eq!(utt["id"], "stt-utterance");
        assert_eq!(utt["verdict"], "slow");
        assert_eq!(utt["ttfaMs"], 7500);
        assert_eq!(utt["detail"], "cpu fallback");
        let sw_utt = utt["switch"].as_object().unwrap();
        assert_eq!(sw_utt["kind"], "mlx");
        assert_eq!(sw_utt["text"], "set voice.stt_engine = \"mlx\"");
        assert!(!sw_utt.contains_key("tier"));
        assert!(!sw_utt.contains_key("cloudSettings"));

        // Cloud switch & missing component shape check.
        let cloud_comp = verdict(
            &ctx(VoiceBenchComponentId::SttUtterance),
            ComponentMeasurement::Measured {
                rtf: 1.8,
                ttfa_ms: 9000,
                detail: None,
            },
        );
        let cloud_json = serde_json::to_value(&cloud_comp).unwrap();
        assert_eq!(cloud_json["switch"]["kind"], "cloud");
        assert_eq!(cloud_json["switch"]["cloudSettings"], CLOUD_SETTINGS_ROUTE);
        assert!(cloud_json["switch"].get("cloud_settings").is_none());

        let missing_comp = verdict(
            &ctx(VoiceBenchComponentId::Tts),
            ComponentMeasurement::Missing {
                detail: "missing at /tmp/tts".to_owned(),
            },
        );
        let missing_json = serde_json::to_value(&missing_comp).unwrap();
        assert_eq!(missing_json["verdict"], "missing");
        assert!(missing_json["rtf"].is_null());
        assert!(missing_json["ttfaMs"].is_null());
        assert!(missing_json["switch"].is_null());
        assert_eq!(missing_json["detail"], "missing at /tmp/tts");
    }

    #[test]
    fn verdict_ok_with_no_local_fix_has_null_switch() {
        for (id, rtf, ttfa_ms) in [
            (VoiceBenchComponentId::Tts, 0.75, 200),
            (VoiceBenchComponentId::SttStream, 0.72, 410),
            (VoiceBenchComponentId::SttUtterance, 0.85, 4250),
        ] {
            let c = verdict(
                &ctx(id),
                ComponentMeasurement::Measured {
                    rtf,
                    ttfa_ms,
                    detail: None,
                },
            );
            assert_eq!(c.verdict, VoiceBenchVerdict::Ok, "{c:?}");
            assert!(
                c.switch.is_none(),
                "ok without cheaper local fix must have null switch (never cloud): {c:?}"
            );
            let json = serde_json::to_value(&c).unwrap();
            assert!(json["switch"].is_null(), "{json}");
        }

        // Apple silicon already running MLX (not on ONNX/CPU) with no smaller tier -> null.
        let mut on_mlx = ctx(VoiceBenchComponentId::SttUtterance);
        on_mlx.apple_silicon = true;
        on_mlx.mlx_available = true;
        on_mlx.running_on_onnx_or_cpu = false;
        on_mlx.mlx_config_key = Some(STT_ENGINE_CONFIG_KEY.to_owned());
        let c = verdict(
            &on_mlx,
            ComponentMeasurement::Measured {
                rtf: 0.80,
                ttfa_ms: 4000,
                detail: None,
            },
        );
        assert_eq!(c.verdict, VoiceBenchVerdict::Ok);
        assert!(c.switch.is_none(), "{c:?}");
    }

    #[test]
    fn verdict_ok_with_local_fix_recommends_mlx_or_smaller_tier() {
        let mut mlx_ctx = ctx(VoiceBenchComponentId::SttUtterance);
        mlx_ctx.apple_silicon = true;
        mlx_ctx.mlx_available = true;
        mlx_ctx.running_on_onnx_or_cpu = true;
        mlx_ctx.mlx_config_key = Some(STT_ENGINE_CONFIG_KEY.to_owned());

        let c_mlx = verdict(
            &mlx_ctx,
            ComponentMeasurement::Measured {
                rtf: 0.80,
                ttfa_ms: 4000,
                detail: None,
            },
        );
        assert_eq!(c_mlx.verdict, VoiceBenchVerdict::Ok);
        let sw_mlx = c_mlx
            .switch
            .as_ref()
            .expect("ok with mlx fix must suggest mlx");
        assert_eq!(sw_mlx.kind, VoiceBenchSwitchKind::Mlx);
        assert_eq!(sw_mlx.text, "set voice.stt_engine = \"mlx\"");
        assert!(sw_mlx.tier.is_none());
        assert!(sw_mlx.cloud_settings.is_none());

        let mut smaller_ctx = ctx(VoiceBenchComponentId::SttStream);
        smaller_ctx.smaller_tier = Some(SmallerTier {
            tier: "small".to_owned(),
            config_key: "voice.dictation_model_dir".to_owned(),
        });

        let c_small = verdict(
            &smaller_ctx,
            ComponentMeasurement::Measured {
                rtf: 0.78,
                ttfa_ms: 420,
                detail: None,
            },
        );
        assert_eq!(c_small.verdict, VoiceBenchVerdict::Ok);
        let sw_small = c_small
            .switch
            .as_ref()
            .expect("ok with smaller tier must suggest smaller-tier");
        assert_eq!(sw_small.kind, VoiceBenchSwitchKind::SmallerTier);
        assert_eq!(sw_small.tier.as_deref(), Some("small"));
        assert_eq!(sw_small.text, "set voice.dictation_model_dir = \"small\"");
        assert!(sw_small.cloud_settings.is_none());
    }

    #[test]
    fn verdict_boundary_and_invalid_rtf_edges() {
        // rtf = 0.51 with fast TTFA -> Ok across all components.
        for (id, ttfa_ms) in [
            (VoiceBenchComponentId::Tts, 100),
            (VoiceBenchComponentId::SttStream, 100),
            (VoiceBenchComponentId::SttUtterance, 100),
        ] {
            let c = verdict(
                &ctx(id),
                ComponentMeasurement::Measured {
                    rtf: 0.51,
                    ttfa_ms,
                    detail: None,
                },
            );
            assert_eq!(c.verdict, VoiceBenchVerdict::Ok, "rtf 0.51 on {id:?}");
        }

        // Exact rtf = 1.00 on both STT components -> Ok.
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::SttStream),
                ComponentMeasurement::Measured {
                    rtf: 1.00,
                    ttfa_ms: 200,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Ok
        );
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::SttUtterance),
                ComponentMeasurement::Measured {
                    rtf: 1.00,
                    ttfa_ms: 5000,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Ok
        );

        // rtf = 0.0 with fast TTFA (including ttfa_ms = 0) -> Fast; with slow TTFA -> Ok.
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::Tts),
                ComponentMeasurement::Measured {
                    rtf: 0.0,
                    ttfa_ms: 0,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Fast
        );
        assert_eq!(
            verdict(
                &ctx(VoiceBenchComponentId::Tts),
                ComponentMeasurement::Measured {
                    rtf: 0.0,
                    ttfa_ms: 400,
                    detail: None,
                },
            )
            .verdict,
            VoiceBenchVerdict::Ok
        );

        // Negative, NaN, +inf, -inf -> Slow; non-finite serializes rtf as None.
        let neg = verdict(
            &ctx(VoiceBenchComponentId::SttStream),
            ComponentMeasurement::Measured {
                rtf: -0.01,
                ttfa_ms: 100,
                detail: None,
            },
        );
        assert_eq!(neg.verdict, VoiceBenchVerdict::Slow);
        assert!(neg.switch.is_some());

        for bad_rtf in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let c = verdict(
                &ctx(VoiceBenchComponentId::SttUtterance),
                ComponentMeasurement::Measured {
                    rtf: bad_rtf,
                    ttfa_ms: 100,
                    detail: None,
                },
            );
            assert_eq!(c.verdict, VoiceBenchVerdict::Slow, "rtf={bad_rtf}");
            assert!(c.rtf.is_none(), "non-finite rtf must become None: {c:?}");
            assert!(c.switch.is_some());
        }
    }

    #[test]
    fn store_corrupt_json_returns_none() {
        let tmp = tempfile::tempdir().unwrap();
        let store = BenchStore::new(tmp.path());
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();

        std::fs::write(store.path(), b"{not valid json").unwrap();
        assert_eq!(store.load().unwrap(), None);

        std::fs::write(store.path(), b"{}").unwrap();
        assert_eq!(store.load().unwrap(), None);
    }

    #[test]
    fn run_capped_times_out_on_hanging_worker() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let t0 = Instant::now();
        let (measurement, clip) = run_capped_with(
            VoiceBenchComponentId::SttStream,
            Duration::from_millis(40),
            move || {
                let _ = release_rx.recv();
                (
                    ComponentMeasurement::Measured {
                        rtf: 0.1,
                        ttfa_ms: 10,
                        detail: None,
                    },
                    None,
                )
            },
        );
        let elapsed = t0.elapsed();
        drop(release_tx);

        assert!(
            elapsed < Duration::from_secs(2),
            "cap took too long: {elapsed:?}"
        );
        assert!(clip.is_none());
        match &measurement {
            ComponentMeasurement::TimedOut { detail } => {
                assert!(detail.contains("timed out"), "{detail}");
            }
            other => panic!("expected TimedOut, got {other:?}"),
        }

        let judged = verdict(&ctx(VoiceBenchComponentId::SttStream), measurement);
        assert_eq!(judged.verdict, VoiceBenchVerdict::Slow);
        assert!(judged.rtf.is_none());
        assert!(judged.ttfa_ms.is_none());
        assert!(judged.switch.is_some());
    }

    #[test]
    fn measure_stt_utterance_missing_skips_clip_synthesis() {
        let tmp = tempfile::tempdir().unwrap();
        let measurer = LocalMeasurer::new(
            tmp.path().to_owned(),
            VoiceConfig::default(),
            Accelerator::Cpu,
        );
        let measurement = measurer.measure_stt_utterance();
        assert!(
            matches!(measurement, ComponentMeasurement::Missing { .. }),
            "expected Missing, got {measurement:?}"
        );
        assert!(
            measurer.clip_16k.lock().is_none(),
            "missing ORT/checkpoint must return before synthesizing a speech clip"
        );
    }
}
