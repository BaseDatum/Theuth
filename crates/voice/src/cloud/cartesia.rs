//! `provider: cartesia` — Sonic `POST {base}/tts/bytes` (JSON in, raw `pcm_s16le` at 24 kHz
//! streamed out). The key goes in `X-API-Key`, with the `Cartesia-Version` this client speaks;
//! `tts_voice` is a voice id. Speech only: transcription stays local (or on another provider).

use std::time::Duration;

use super::{Backend, CloudSpeech, Decoder, Tx};

/// `provider: cartesia`.
pub(super) struct Cartesia;

/// The API version these requests are written against.
const VERSION: &str = "2025-04-16";
const TTS_MODEL: &str = "sonic-2";
/// "Barbershop Man", a stock voice every account has.
const VOICE: &str = "a0e99841-438c-4a64-b679-ae501e7d6091";

#[async_trait::async_trait]
impl Backend for Cartesia {
    fn default_base_url(&self) -> &'static str {
        "https://api.cartesia.ai"
    }

    async fn transcribe(
        &self,
        _cfg: &CloudSpeech,
        _key: Option<&str>,
        _pcm16k: &[f32],
        _wait: Duration,
    ) -> anyhow::Result<String> {
        anyhow::bail!(
            "Cartesia is speech-only here; voice.stt_engine: cloud needs another provider"
        )
    }

    async fn speak(
        &self,
        cfg: &CloudSpeech,
        key: Option<&str>,
        input: &str,
        tx: &Tx,
    ) -> anyhow::Result<bool> {
        let url = cfg.endpoint("tts/bytes");
        let model = cfg.tts_model_or(TTS_MODEL);
        let voice = cfg.tts_voice_or(VOICE);
        tracing::info!(url = %url, model = %model, voice = %voice, chars = input.chars().count(), "voice: cloud tts request");
        let body = serde_json::json!({
            "model_id": model,
            "transcript": input,
            "voice": { "mode": "id", "id": voice },
            "output_format": {
                "container": "raw",
                "encoding": "pcm_s16le",
                "sample_rate": crate::speak::SAMPLE_RATE,
            },
        });
        let mut req = super::http()
            .post(&url)
            .header("Cartesia-Version", VERSION)
            .json(&body);
        if let Some(k) = key {
            req = req.header("X-API-Key", k);
        }
        let resp = super::checked(cfg, req.send().await?).await?;
        super::pump(resp, Decoder::new(), tx).await
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::tests::{collect, s16};
    use super::super::*;
    use super::*;

    /// Model, voice and key name left at the `openai` defaults: Cartesia's own apply.
    fn cfg(server: &MockServer) -> CloudSpeech {
        CloudSpeech {
            provider: Provider::Cartesia,
            base_url: server.uri(),
            api_key_secret: "test.key".into(),
            ..CloudSpeech::default()
        }
    }

    #[tokio::test]
    async fn tts_streams_raw_pcm_s16le_at_24k() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/tts/bytes"))
            .and(header("x-api-key", "sk-test"))
            .and(header("cartesia-version", VERSION))
            .and(body_json(serde_json::json!({
                "model_id": "sonic-2",
                "transcript": "One.",
                "voice": {"mode": "id", "id": VOICE},
                "output_format": {"container": "raw", "encoding": "pcm_s16le", "sample_rate": 24000},
            })))
            // An odd byte count: the last sample's half is dropped, nothing else.
            .respond_with(ResponseTemplate::new(200).set_body_bytes({
                let mut b = s16(&[8192; 1200]);
                b.push(0);
                b
            }))
            .expect(1)
            .mount(&server)
            .await;
        let synth = CloudSynth::with(cfg(&server), Some("sk-test".into()));
        let pcm = tokio::task::spawn_blocking(move || collect(&synth, "One.").unwrap())
            .await
            .unwrap();
        assert_eq!(pcm.len(), 1200);
        assert!(pcm.iter().all(|&s| (s - 0.25).abs() < 1e-6));
    }

    #[tokio::test]
    async fn refused_key_names_the_vault_secret_and_stt_says_speech_only() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(401).set_body_string("{\"error\":\"Invalid API key\"}"),
            )
            .mount(&server)
            .await;
        let c = cfg(&server);
        let (tts, stt) = tokio::task::spawn_blocking(move || {
            let tts = CloudSynth::with(c.clone(), Some("sk-test".into()))
                .stream("Hi.", "v")
                .err()
                .map(|e| format!("{e:#}"));
            let stt = transcribe_with(
                &c,
                Some("sk-test".into()),
                &[0.0; 160],
                Duration::from_secs(5),
            )
            .unwrap_err();
            (tts.expect("refused"), format!("{stt:#}"))
        })
        .await
        .unwrap();
        assert!(
            tts.contains("401") && tts.contains("`test.key`") && !tts.contains("sk-test"),
            "{tts}"
        );
        assert!(stt.contains("speech-only"), "{stt}");
    }

    /// `CARTESIA_API_KEY` holds a real key.
    #[tokio::test]
    #[ignore = "network: needs CARTESIA_API_KEY"]
    async fn live_speech() {
        let Ok(key) = std::env::var("CARTESIA_API_KEY") else {
            return;
        };
        let c = CloudSpeech {
            provider: Provider::Cartesia,
            ..CloudSpeech::default()
        };
        let pcm = tokio::task::spawn_blocking(move || {
            collect(&CloudSynth::with(c, Some(key)), "The quick brown fox.").unwrap()
        })
        .await
        .unwrap();
        assert!(pcm.len() > SAMPLE_RATE as usize / 2, "{}", pcm.len());
    }
}
