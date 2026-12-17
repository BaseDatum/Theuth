//! `provider: fish` — Fish Audio `POST {base}/tts` (JSON in, `pcm` at 24 kHz streamed out; a
//! WAV answer is decoded too). `Authorization: Bearer`; the `model` header picks the model,
//! `tts_voice` is the `reference_id` (empty: Fish's default voice). Speech only: transcription
//! stays local (or on another provider).

use std::time::Duration;

use super::{Backend, CloudSpeech, Decoder, Tx};

/// `provider: fish`.
pub(super) struct Fish;

const TTS_MODEL: &str = "s1";

#[async_trait::async_trait]
impl Backend for Fish {
    fn default_base_url(&self) -> &'static str {
        "https://api.fish.audio/v1"
    }

    async fn transcribe(
        &self,
        _cfg: &CloudSpeech,
        _key: Option<&str>,
        _pcm16k: &[f32],
        _wait: Duration,
    ) -> anyhow::Result<String> {
        anyhow::bail!(
            "Fish Audio is speech-only here; voice.stt_engine: cloud needs another provider"
        )
    }

    async fn speak(
        &self,
        cfg: &CloudSpeech,
        key: Option<&str>,
        input: &str,
        tx: &Tx,
    ) -> anyhow::Result<bool> {
        let url = cfg.endpoint("tts");
        let model = cfg.tts_model_or(TTS_MODEL);
        let voice = cfg.tts_voice_or("");
        tracing::info!(url = %url, model = %model, voice = %voice, chars = input.chars().count(), "voice: cloud tts request");
        let mut body = serde_json::json!({
            "text": input,
            "format": "pcm",
            "sample_rate": crate::speak::SAMPLE_RATE,
        });
        if !voice.is_empty() {
            body["reference_id"] = voice.into();
        }
        let mut req = super::http().post(&url).header("model", model).json(&body);
        if let Some(k) = key {
            req = req.bearer_auth(k);
        }
        let resp = super::checked(cfg, req.send().await?).await?;
        super::pump(resp, Decoder::new(), tx).await
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::openai::wav16;
    use super::super::tests::{collect, s16};
    use super::super::*;

    fn cfg(server: &MockServer) -> CloudSpeech {
        CloudSpeech {
            provider: Provider::Fish,
            base_url: format!("{}/v1", server.uri()),
            tts_voice: "7f92f8afb8ec43bf81429cc1c9199cb1".into(),
            api_key_secret: "test.key".into(),
            ..CloudSpeech::default()
        }
    }

    #[tokio::test]
    async fn tts_streams_pcm_24k_for_the_reference_voice() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/tts"))
            .and(header("authorization", "Bearer sk-test"))
            .and(header("model", "s1"))
            .and(body_json(serde_json::json!({
                "text": "One.",
                "format": "pcm",
                "sample_rate": 24000,
                "reference_id": "7f92f8afb8ec43bf81429cc1c9199cb1",
            })))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(s16(&[16384; 2400])))
            .expect(1)
            .mount(&server)
            .await;
        let synth = CloudSynth::with(cfg(&server), Some("sk-test".into()));
        let pcm = tokio::task::spawn_blocking(move || collect(&synth, "One.").unwrap())
            .await
            .unwrap();
        assert_eq!(pcm.len(), 2400);
        assert!(pcm.iter().all(|&s| (s - 0.5).abs() < 1e-6));
    }

    #[tokio::test]
    async fn tts_wav_answer_without_a_voice_is_resampled() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/tts"))
            .and(body_json(serde_json::json!({
                "text": "One.", "format": "pcm", "sample_rate": 24000,
            })))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(wav16(&[0.25; 16_000])))
            .mount(&server)
            .await;
        let mut c = cfg(&server);
        c.tts_voice = String::new();
        let synth = CloudSynth::with(c, None);
        let pcm = tokio::task::spawn_blocking(move || collect(&synth, "One.").unwrap())
            .await
            .unwrap();
        assert!((23_000..=25_000).contains(&pcm.len()), "{}", pcm.len());
    }

    #[tokio::test]
    async fn refused_key_names_the_vault_secret_and_stt_says_speech_only() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Invalid token"))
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

    /// `FISH_API_KEY` holds a real key.
    #[tokio::test]
    #[ignore = "network: needs FISH_API_KEY"]
    async fn live_speech() {
        let Ok(key) = std::env::var("FISH_API_KEY") else {
            return;
        };
        let c = CloudSpeech {
            provider: Provider::Fish,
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
