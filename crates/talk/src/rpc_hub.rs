use std::path::PathBuf;

use crate as talk;
use agent::{Agents, GetPolishModel};
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, ask, send};
use talk::rpc_support::dictation;

/// Hub RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(owner = "talk", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait TalkHubApi {
    /// 153 F1: the live user-facing `voice.*` settings — what `set_shape`, `set_end_phrases`,
    /// `set_input_devices` and `set_polish_model` left behind, plus the config-only keys.
    #[method(name = "voice_settings")]
    async fn voice_settings(&self) -> RpcResult<voice::VoiceSettings>;
    /// `voice.stt_engine` in effect and the MLX engine (202 §4, §5): `available` (with the reason
    /// in `state` when not: not Apple silicon, no `mlx.metallib`) and absent | downloading
    /// (bytes) | ready | failed. Poll it for download progress.
    #[method(name = "voice_mlx_status")]
    async fn voice_mlx_status(&self) -> RpcResult<voice::mlx::MlxStatus>;
    /// The explicit MLX download (202 §4): the ~2.5 GB weights from the hub.
    /// Returns at once with the state; progress via `voice_mlx_status`.
    #[method(name = "voice_mlx_download")]
    async fn voice_mlx_download(&self) -> RpcResult<voice::mlx::MlxState>;
    /// Run the local speech benchmark for `components` (or all three when omitted: `tts`,
    /// `stt-stream`, `stt-utterance`), store the result at `<data_dir>/voice/bench-last.json`,
    /// and return it. Runs on a blocking task with a 30 s cap per component.
    #[method(name = "voice_bench")]
    async fn voice_bench(
        &self,
        components: Option<Vec<voice::bench::VoiceBenchComponentId>>,
    ) -> RpcResult<voice::bench::VoiceBenchRun>;
    /// The last stored speech benchmark run (`<data_dir>/voice/bench-last.json`), or `null` if
    /// none has run yet. Never runs a benchmark.
    #[method(name = "voice_bench_last")]
    async fn voice_bench_last(&self) -> RpcResult<Option<voice::bench::VoiceBenchRun>>;
}

/// Run a benchmark through `measurer` on a blocking thread and persist the result under `data_dir`.
async fn run_voice_bench<M>(
    data_dir: PathBuf,
    measurer: M,
    components: Option<Vec<voice::bench::VoiceBenchComponentId>>,
) -> RpcResult<voice::bench::VoiceBenchRun>
where
    M: voice::bench::VoiceBenchMeasurer + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let run = voice::bench::run_with(&measurer, components.as_deref());
        voice::bench::BenchStore::new(&data_dir)
            .save(&run)
            .map_err(|e| format!("voice_bench save: {e:#}"))?;
        Ok::<_, String>(run)
    })
    .await
    .map_err(|e| rpc_core::failed(e.to_string()))?
    .map_err(rpc_core::failed)
}

/// Read the last stored benchmark run under `data_dir` without running any measurement.
async fn read_voice_bench_last(
    data_dir: PathBuf,
) -> RpcResult<Option<voice::bench::VoiceBenchRun>> {
    tokio::task::spawn_blocking(move || {
        voice::bench::BenchStore::new(&data_dir)
            .load()
            .map_err(|e| format!("voice_bench_last load: {e:#}"))
    })
    .await
    .map_err(|e| rpc_core::failed(e.to_string()))?
    .map_err(rpc_core::failed)
}

#[async_trait]
impl TalkHubApiServer for Server {
    async fn voice_settings(&self) -> RpcResult<voice::VoiceSettings> {
        let mut settings = send(&dictation()?, voice::CurrentSettings).await?;
        // The live slot (`set_polish_model`), not the one read at startup.
        settings.polish_model = ask::<Agents, _>(agent::AGENT_ACTOR, GetPolishModel)
            .await?
            .map(|m| m.id);
        settings.polish_enabled =
            ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetPolishEnabled).await?;
        Ok(settings)
    }

    async fn voice_mlx_status(&self) -> RpcResult<voice::mlx::MlxStatus> {
        let data_dir = self.rt.data_dir.clone();
        tokio::task::spawn_blocking(move || voice::mlx::status(&data_dir))
            .await
            .map_err(|e| rpc_core::failed(e.to_string()))
    }

    async fn voice_mlx_download(&self) -> RpcResult<voice::mlx::MlxState> {
        let data_dir = self.rt.data_dir.clone();
        let state = voice::mlx::state(&data_dir);
        if matches!(
            state,
            voice::mlx::MlxState::Unavailable { .. }
                | voice::mlx::MlxState::Ready
                | voice::mlx::MlxState::Downloading { .. }
        ) {
            return Ok(state);
        }
        tokio::spawn(async move {
            let _ = voice::mlx::install(&data_dir).await;
        });
        Ok(voice::mlx::MlxState::Downloading {
            done_bytes: 0,
            total_bytes: 0,
        })
    }

    async fn voice_bench(
        &self,
        components: Option<Vec<voice::bench::VoiceBenchComponentId>>,
    ) -> RpcResult<voice::bench::VoiceBenchRun> {
        let data_dir = self.rt.data_dir.clone();
        let voice_cfg: voice::VoiceConfig = self.rt.section("voice").unwrap_or_default();
        let measurer = voice::bench::LocalMeasurer::from_process(data_dir.clone(), voice_cfg);
        run_voice_bench(data_dir, measurer, components).await
    }

    async fn voice_bench_last(&self) -> RpcResult<Option<voice::bench::VoiceBenchRun>> {
        read_voice_bench_last(self.rt.data_dir.clone()).await
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(TalkHubApiServer::into_rpc(server), rpc_descriptors())
        .expect("talk RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use voice::bench::{
        CLOUD_SETTINGS_ROUTE, ComponentContext, ComponentMeasurement, STT_ENGINE_CONFIG_KEY,
        VoiceBenchComponentId, VoiceBenchMachine, VoiceBenchMeasurer,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir()
                .join(format!("theuth-voice-bench-rpc-{}", uuid::Uuid::now_v7()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone)]
    struct FakeMeasurer;

    impl VoiceBenchMeasurer for FakeMeasurer {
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
                    rtf: 0.15,
                    ttfa_ms: 85,
                    detail: None,
                },
                VoiceBenchComponentId::SttStream => ComponentMeasurement::Measured {
                    rtf: 1.35,
                    ttfa_ms: 720,
                    detail: None,
                },
                VoiceBenchComponentId::SttUtterance => ComponentMeasurement::Measured {
                    rtf: 1.2,
                    ttfa_ms: 6000,
                    detail: None,
                },
            }
        }
    }

    struct FakeBenchServer {
        data_dir: PathBuf,
        measurer: FakeMeasurer,
    }

    #[async_trait]
    impl TalkHubApiServer for FakeBenchServer {
        async fn voice_settings(&self) -> RpcResult<voice::VoiceSettings> {
            Err(rpc_core::failed("unused in bench test"))
        }

        async fn voice_mlx_status(&self) -> RpcResult<voice::mlx::MlxStatus> {
            Err(rpc_core::failed("unused in bench test"))
        }

        async fn voice_mlx_download(&self) -> RpcResult<voice::mlx::MlxState> {
            Err(rpc_core::failed("unused in bench test"))
        }

        async fn voice_bench(
            &self,
            components: Option<Vec<VoiceBenchComponentId>>,
        ) -> RpcResult<voice::bench::VoiceBenchRun> {
            run_voice_bench(self.data_dir.clone(), self.measurer.clone(), components).await
        }

        async fn voice_bench_last(&self) -> RpcResult<Option<voice::bench::VoiceBenchRun>> {
            read_voice_bench_last(self.data_dir.clone()).await
        }
    }

    async fn call_json(
        module: &jsonrpsee::RpcModule<FakeBenchServer>,
        method: &str,
        params: Value,
    ) -> Value {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let (resp, _) = module.raw_json_request(&req.to_string(), 1).await.unwrap();
        let v: Value = serde_json::from_str(resp.get()).unwrap();
        assert!(v.get("error").is_none(), "unexpected RPC error: {v}");
        v["result"].clone()
    }

    #[tokio::test]
    async fn voice_bench_and_last_wire_contract_and_persistence() {
        let dir = TempDir::new();
        let module = TalkHubApiServer::into_rpc(FakeBenchServer {
            data_dir: dir.0.clone(),
            measurer: FakeMeasurer,
        });

        // Before any run: voice_bench_last returns null and never runs anything.
        let before = call_json(&module, "voice_bench_last", json!([])).await;
        assert!(before.is_null(), "expected null before first run: {before}");

        // Omitting components via named empty object runs all three.
        let run = call_json(&module, "voice_bench", json!({})).await;
        let obj = run.as_object().expect("run object");
        assert!(obj.contains_key("atMs"), "missing atMs: {run}");
        assert!(
            !obj.contains_key("at_ms"),
            "unexpected snake_case at_ms: {run}"
        );
        assert_eq!(run["machine"]["accelerator"], "auto");
        assert_eq!(
            run["machine"]["label"],
            "aarch64-apple-darwin (Apple silicon)"
        );
        assert_eq!(run["summary"]["ok"], false);
        assert!(run["summary"]["text"].is_string());

        let comps = run["components"].as_array().expect("components array");
        assert_eq!(comps.len(), 3);

        // Component 0: tts (fast -> null switch, exact camelCase ttfaMs)
        let tts = comps[0].as_object().unwrap();
        assert_eq!(tts["id"], "tts");
        assert_eq!(tts["label"], "TTS");
        assert_eq!(tts["tier"], voice::TTS_MODEL_SUBDIR);
        assert_eq!(tts["rtf"], 0.15);
        assert_eq!(tts["ttfaMs"], 85);
        assert!(!tts.contains_key("ttfa_ms"));
        assert_eq!(tts["verdict"], "fast");
        assert!(tts["switch"].is_null());

        // Component 1: stt-stream (slow -> cloud switch with cloudSettings)
        let stream = comps[1].as_object().unwrap();
        assert_eq!(stream["id"], "stt-stream");
        assert_eq!(stream["ttfaMs"], 720);
        assert_eq!(stream["verdict"], "slow");
        let sw_stream = stream["switch"].as_object().expect("cloud switch");
        assert_eq!(sw_stream["kind"], "cloud");
        assert_eq!(sw_stream["cloudSettings"], CLOUD_SETTINGS_ROUTE);
        assert!(!sw_stream.contains_key("cloud_settings"));

        // Component 2: stt-utterance (slow on Apple silicon ONNX -> mlx switch)
        let utt = comps[2].as_object().unwrap();
        assert_eq!(utt["id"], "stt-utterance");
        assert_eq!(utt["ttfaMs"], 6000);
        assert_eq!(utt["verdict"], "slow");
        let sw_utt = utt["switch"].as_object().expect("mlx switch");
        assert_eq!(sw_utt["kind"], "mlx");
        assert_eq!(sw_utt["text"], "set voice.stt_engine = \"mlx\"");

        // Stored on disk and readable from the same handler.
        let after = call_json(&module, "voice_bench_last", json!([])).await;
        assert_eq!(after, run);

        // Re-open on a fresh handler over the same data_dir: survives restart.
        let fresh = TalkHubApiServer::into_rpc(FakeBenchServer {
            data_dir: dir.0.clone(),
            measurer: FakeMeasurer,
        });
        let persisted = call_json(&fresh, "voice_bench_last", json!([])).await;
        assert_eq!(persisted, run);

        // Subset call via named params replaces the stored run.
        let subset = call_json(&fresh, "voice_bench", json!({ "components": ["tts"] })).await;
        assert_eq!(subset["components"].as_array().unwrap().len(), 1);
        assert_eq!(subset["components"][0]["id"], "tts");
        assert_eq!(subset["summary"]["ok"], true);
        assert_eq!(subset["summary"]["text"], "realtime OK");

        let replaced = call_json(&fresh, "voice_bench_last", json!([])).await;
        assert_eq!(replaced, subset);
    }

    #[test]
    fn voice_bench_descriptors_match_pinned_wire_names() {
        let descs = rpc_descriptors();
        let bench = descs
            .methods
            .iter()
            .find(|m| m.name == "voice_bench")
            .expect("voice_bench descriptor");
        assert_eq!(bench.params.len(), 1);
        assert_eq!(bench.params[0].name, "components");
        assert!(bench.params[0].optional);

        let last = descs
            .methods
            .iter()
            .find(|m| m.name == "voice_bench_last")
            .expect("voice_bench_last descriptor");
        assert!(last.params.is_empty());
    }

    #[tokio::test]
    async fn voice_bench_last_returns_null_on_corrupt_store() {
        let dir = TempDir::new();
        let path = voice::bench::store_path(&dir.0);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{corrupt json").unwrap();

        let module = TalkHubApiServer::into_rpc(FakeBenchServer {
            data_dir: dir.0.clone(),
            measurer: FakeMeasurer,
        });
        let res = call_json(&module, "voice_bench_last", json!([])).await;
        assert!(
            res.is_null(),
            "corrupt store must yield null, not error: {res}"
        );
    }
}
