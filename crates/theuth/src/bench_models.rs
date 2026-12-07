//! `t --bench-models [--accelerator X]` (58 step 12): what the local models actually run on.
//! Loads ONNX Runtime and prints its path and the execution provider sessions get, runs the
//! STT encoder once on 5 s of silence, opens the decision checkpoint and runs one question —
//! every step with its wall time — and says what is missing. Exit 0 when everything ran,
//! 2 when a runtime or a model is absent (the lines above name what and where).
//! `$ORT_DYLIB_PATH` is honoured like everywhere else (`models::onnx::ort_lib`).

use std::path::Path;
use std::time::Instant;

use decision::candle::Loaded;
use decision::{Candidate, DecisionConfig, Question};
use models::accelerator::Accelerator;
use voice::VoiceConfig;
use voice::bench::{
    BenchStore, LocalMeasurer, SPEECH, VoiceBenchMeasurer, VoiceBenchVerdict, render, run_with,
};

/// Exit code for "a model or the runtime is missing".
pub const MISSING: i32 = 2;

pub fn run(
    data_dir: &Path,
    decision_cfg: &DecisionConfig,
    voice_cfg: &VoiceConfig,
    accelerator: Accelerator,
) -> i32 {
    models::accelerator::set(accelerator);
    println!(
        "platform: {}  accelerator: {}",
        platform::target::target_triple(),
        accelerator.name()
    );
    let mut missing = false;
    let mut synthesized_clip: Option<Vec<f32>> = None;

    // ONNX Runtime and the STT encoder.
    match models::onnx::ort_lib(data_dir) {
        Err(e) => {
            missing = true;
            println!("onnxruntime: missing — {e}");
        }
        Ok(lib) => {
            println!("onnxruntime: {}", lib.display());
            println!("onnxruntime ep: {}", models::onnx::ep());
            let plugin = models::onnx::webgpu_plugin_path(data_dir);
            println!(
                "onnxruntime webgpu plugin: {} ({})",
                plugin.display(),
                if plugin.is_file() {
                    "present"
                } else {
                    "absent"
                }
            );
            for d in models::onnx::devices() {
                println!("onnxruntime device: {d}");
            }
            if let Some(d) = models::onnx::webgpu_device() {
                println!("onnxruntime webgpu device: {d}");
            }
            let dir = data_dir.join("models").join(voice::TDT_MODEL_SUBDIR);
            if !dir.is_dir() {
                missing = true;
                println!("stt: missing — no checkpoint at {}", dir.display());
            } else {
                let t = Instant::now();
                match voice::Engine::load(&dir, data_dir) {
                    Err(e) => println!("stt: failed to load {}: {e:#}", dir.display()),
                    Ok(engine) => {
                        println!(
                            "stt load: {} ms ({})",
                            t.elapsed().as_millis(),
                            dir.display()
                        );
                        let silence = vec![0.0f32; 16_000 * 5];
                        let mut first = 0u128;
                        for pass in ["first", "second"] {
                            let t = Instant::now();
                            match engine.transcribe(&silence, false) {
                                Ok(p) => {
                                    let ms = t.elapsed().as_millis();
                                    if pass == "first" {
                                        first = ms;
                                    } else {
                                        println!(
                                            "stt first-run overhead (shader/graph compile): {} ms",
                                            first.saturating_sub(ms)
                                        );
                                    }
                                    println!(
                                        "stt {pass} run, 5 s silence: {ms} ms (text {:?})",
                                        p.text
                                    );
                                }
                                Err(e) => println!("stt {pass} run: failed: {e:#}"),
                            }
                        }
                        // A real utterance: silence transcribing to "" proves nothing about the EP.
                        let tts = data_dir.join("models").join(voice::TTS_MODEL_SUBDIR);
                        let t = Instant::now();
                        match voice::speech_sample(&tts, "peter_yearsley", SPEECH) {
                            Err(e) => println!(
                                "stt speech clip: none — {e:#} (pocket-tts at {})",
                                tts.display()
                            ),
                            Ok(pcm) => {
                                println!(
                                    "stt speech clip: {:.1} s synthesized in {} ms (expect {SPEECH:?})",
                                    pcm.len() as f32 / 16_000.0,
                                    t.elapsed().as_millis()
                                );
                                let t = Instant::now();
                                match engine.transcribe(&pcm, false) {
                                    Ok(p) => println!(
                                        "stt third run, speech: {} ms (text {:?})",
                                        t.elapsed().as_millis(),
                                        p.text
                                    ),
                                    Err(e) => println!("stt third run: failed: {e:#}"),
                                }
                                synthesized_clip = Some(pcm);
                            }
                        }
                    }
                }
            }
        }
    }

    // The decision checkpoint on candle.
    let dir = decision_cfg.model_dir_in(data_dir);
    if !dir.is_dir() {
        missing = true;
        println!("decision: missing — no checkpoint at {}", dir.display());
    } else {
        let gpu = decision_cfg.device.gpu();
        println!("decision asks for: {gpu:?} {:?}", gpu.dtype());
        let t = Instant::now();
        match Loaded::open(&dir, gpu, gpu.dtype()) {
            Err(e) => println!("decision: failed to load {}: {e:#}", dir.display()),
            Ok(m) => {
                println!(
                    "decision load: {} ms on {:?} {:?} ({})",
                    t.elapsed().as_millis(),
                    m.device.location(),
                    m.dtype,
                    dir.display()
                );
                let q = Question::Choice {
                    instructions: "which cached brief is the subject being discussed".into(),
                    candidates: (0..3)
                        .map(|i| Candidate {
                            id: format!("BRIEF-{i}"),
                            text: format!("brief {i}: an incident in service {i}"),
                        })
                        .collect(),
                    state: "The database in service 1 has been paging since 03:00.".into(),
                };
                match m.build(&q) {
                    Err(e) => println!("decision build: {e}"),
                    Ok(seq) => {
                        for pass in ["first", "second"] {
                            let t = Instant::now();
                            match m.run(std::slice::from_ref(&seq)) {
                                Ok(out) => println!(
                                    "decision {pass} ask, {} tokens: {} ms (probs {:?})",
                                    seq.input_ids.len(),
                                    t.elapsed().as_millis(),
                                    out.first().map(|r| r.probs.clone()).unwrap_or_default()
                                ),
                                Err(e) => println!("decision {pass} ask: failed: {e:#}"),
                            }
                        }
                    }
                }
            }
        }
    }

    // Shared speech benchmark (TTS, streaming STT, whole-utterance STT), persisted for RPC.
    let mut measurer = LocalMeasurer::new(data_dir.to_owned(), voice_cfg.clone(), accelerator);
    if let Some(clip) = synthesized_clip {
        measurer = measurer.with_clip_16k(clip);
    }
    let (report, speech_missing) = run_speech_bench(data_dir, &measurer);
    if speech_missing {
        missing = true;
    }
    println!("{report}");

    if missing { MISSING } else { 0 }
}

/// Run the shared speech benchmark via `measurer`, persist it for `voice_bench_last`, and return
/// `(rendered_cli_lines, any_component_missing)`.
fn run_speech_bench<M: VoiceBenchMeasurer>(data_dir: &Path, measurer: &M) -> (String, bool) {
    let bench_run = run_with(measurer, None);
    if let Err(e) = BenchStore::new(data_dir).save(&bench_run) {
        tracing::warn!("voice bench: failed to store last run: {e:#}");
    }
    let any_missing = bench_run
        .components
        .iter()
        .any(|c| c.verdict == VoiceBenchVerdict::Missing);
    (render(&bench_run), any_missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use voice::bench::{
        ComponentContext, ComponentMeasurement, STT_ENGINE_CONFIG_KEY, VoiceBenchComponentId,
        VoiceBenchMachine, VoiceBenchSwitchKind,
    };

    struct FakeCliMeasurer {
        missing_stream: bool,
    }

    impl VoiceBenchMeasurer for FakeCliMeasurer {
        fn machine(&self) -> VoiceBenchMachine {
            VoiceBenchMachine {
                accelerator: "auto".to_owned(),
                label: "aarch64-apple-darwin (Apple silicon)".to_owned(),
            }
        }

        fn context(&self, component: VoiceBenchComponentId) -> ComponentContext {
            match component {
                VoiceBenchComponentId::Tts => ComponentContext {
                    id: component,
                    label: component.label().to_owned(),
                    tier: voice::TTS_MODEL_SUBDIR.to_owned(),
                    apple_silicon: true,
                    mlx_available: false,
                    running_on_onnx_or_cpu: false,
                    mlx_config_key: None,
                    smaller_tier: None,
                },
                VoiceBenchComponentId::SttStream => ComponentContext {
                    id: component,
                    label: component.label().to_owned(),
                    tier: voice::STREAMING_MODEL_SUBDIR.to_owned(),
                    apple_silicon: true,
                    mlx_available: false,
                    running_on_onnx_or_cpu: true,
                    mlx_config_key: None,
                    smaller_tier: None,
                },
                VoiceBenchComponentId::SttUtterance => ComponentContext {
                    id: component,
                    label: component.label().to_owned(),
                    tier: voice::TDT_MODEL_SUBDIR.to_owned(),
                    apple_silicon: true,
                    mlx_available: true,
                    running_on_onnx_or_cpu: true,
                    mlx_config_key: Some(STT_ENGINE_CONFIG_KEY.to_owned()),
                    smaller_tier: None,
                },
            }
        }

        fn measure(&self, component: VoiceBenchComponentId) -> ComponentMeasurement {
            match component {
                VoiceBenchComponentId::Tts => ComponentMeasurement::Measured {
                    rtf: 0.18,
                    ttfa_ms: 95,
                    detail: None,
                },
                VoiceBenchComponentId::SttStream if self.missing_stream => {
                    ComponentMeasurement::Missing {
                        detail: "streaming STT checkpoint missing at /tmp/nemotron".to_owned(),
                    }
                }
                VoiceBenchComponentId::SttStream => ComponentMeasurement::Measured {
                    rtf: 0.72,
                    ttfa_ms: 410,
                    detail: None,
                },
                VoiceBenchComponentId::SttUtterance => ComponentMeasurement::Measured {
                    rtf: 1.45,
                    ttfa_ms: 7250,
                    detail: None,
                },
            }
        }
    }

    #[test]
    fn bench_models_renders_rtf_ttfa_verdict_and_persists_last_run() {
        let tmp = tempfile::tempdir().unwrap();
        let (out, any_missing) = run_speech_bench(
            tmp.path(),
            &FakeCliMeasurer {
                missing_stream: false,
            },
        );
        assert!(!any_missing);
        assert!(
            out.contains("tts (pocket-tts-en-2026-10): RTF 0.18, TTFA 95 ms — fast"),
            "{out}"
        );
        assert!(
            out.contains("stt-stream (nemotron-streaming-en): RTF 0.72, TTFA 410 ms — ok"),
            "{out}"
        );
        assert!(
            out.contains("stt-utterance (parakeet-tdt): RTF 1.45, TTFA 7250 ms — slow"),
            "{out}"
        );
        let verdict_line = out.lines().last().expect("verdict line");
        assert_eq!(
            verdict_line,
            "verdict: Whole-utterance STT too slow (RTF 1.45) — switch: set voice.stt_engine = \"mlx\""
        );

        let stored = BenchStore::new(tmp.path())
            .load()
            .unwrap()
            .expect("persisted run");
        assert_eq!(stored.components.len(), 3);
        assert!(
            stored.components[1].switch.is_none(),
            "ok without cheaper local fix must have null switch: {:?}",
            stored.components[1]
        );
        assert_eq!(
            stored.components[2].switch.as_ref().map(|s| s.kind),
            Some(VoiceBenchSwitchKind::Mlx)
        );
        assert_eq!(format!("verdict: {}", stored.summary.text), verdict_line);
    }

    #[test]
    fn bench_models_flags_missing_component_for_exit_code() {
        let tmp = tempfile::tempdir().unwrap();
        let (out, any_missing) = run_speech_bench(
            tmp.path(),
            &FakeCliMeasurer {
                missing_stream: true,
            },
        );
        assert!(any_missing);
        assert!(
            out.contains("stt-stream: missing — streaming STT checkpoint missing at /tmp/nemotron"),
            "{out}"
        );
        assert!(out.contains("missing: Streaming STT"), "{out}");
    }
}
