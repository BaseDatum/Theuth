//! `provider: deepgram` — Nova `POST {base}/listen` (a 16 kHz WAV body, JSON out) and Aura
//! `POST {base}/speak?encoding=linear16&sample_rate=24000&container=none` (JSON in, raw 16-bit
//! 24 kHz streamed out). The key goes in `Authorization: Token`. Aura models name the voice
//! (`aura-2-thalia-en`), so `tts_model` picks it and `tts_voice` is unused.
//!
//! A thin REST client: the `deepgram` crate pins its own reqwest and adds a dependency tree for
//! two requests.

use std::time::Duration;

use super::openai::wav16;
use super::{Backend, CloudSpeech, Decoder, STT_RATE, Tx};

/// `provider: deepgram`.
pub(super) struct Deepgram;

const STT_MODEL: &str = "nova-3";
const TTS_MODEL: &str = "aura-2-thalia-en";

#[async_trait::async_trait]
impl Backend for Deepgram {
    fn default_base_url(&self) -> &'static str {
        "https://api.deepgram.com/v1"
    }

    /// Aura's limit per request.
    fn max_input(&self) -> usize {
        2_000
    }

    async fn transcribe(
        &self,
        cfg: &CloudSpeech,
        key: Option<&str>,
        pcm16k: &[f32],
        wait: Duration,
    ) -> anyhow::Result<String> {
        let url = cfg.endpoint("listen");
        let model = cfg.stt_model_or(STT_MODEL);
        tracing::info!(url = %url, model = %model, audio_ms = pcm16k.len() as u64 * 1000 / u64::from(STT_RATE), "voice: cloud stt request");
        let mut req = super::http()
            .post(&url)
            .query(&[("model", model), ("smart_format", "true")])
            .header(reqwest::header::CONTENT_TYPE, "audio/wav")
            .timeout(wait)
            .body(wav16(pcm16k));
        if let Some(k) = key {
            req = req.header(reqwest::header::AUTHORIZATION, format!("Token {k}"));
        }
        let bytes = super::checked(cfg, req.send().await?)
            .await?
            .bytes()
            .await?;
        let reply: serde_json::Value = serde_json::from_slice(&bytes)?;
        // No speech: Deepgram answers with an empty transcript, or no alternatives at all.
        Ok(reply
            .pointer("/results/channels/0/alternatives/0/transcript")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    async fn speak(
        &self,
        cfg: &CloudSpeech,
        key: Option<&str>,
        input: &str,
        tx: &Tx,
    ) -> anyhow::Result<bool> {
        let url = cfg.endpoint("speak");
        let model = cfg.tts_model_or(TTS_MODEL);
        tracing::info!(url = %url, model = %model, chars = input.chars().count(), "voice: cloud tts request");
        let mut req = super::http()
            .post(&url)
            .query(&[
                ("model", model),
                ("encoding", "linear16"),
                ("sample_rate", "24000"),
                ("container", "none"),
            ])
            .json(&serde_json::json!({ "text": input }));
        if let Some(k) = key {
            req = req.header(reqwest::header::AUTHORIZATION, format!("Token {k}"));
        }
        let resp = super::checked(cfg, req.send().await?).await?;
        super::pump(resp, Decoder::new(), tx).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::tests::{Vault, collect, s16};
    use super::super::*;
    use super::*;

    /// Models and key name left at the `openai` defaults: Deepgram's own apply.
    fn cfg(server: &MockServer) -> CloudSpeech {
        CloudSpeech {
            provider: Provider::Deepgram,
            base_url: format!("{}/v1", server.uri()),
            api_key_secret: "test.key".into(),
            ..CloudSpeech::default()
        }
    }

    #[tokio::test]
    async fn stt_posts_the_wav_to_nova_3_with_a_token_header() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/listen"))
            .and(query_param("model", "nova-3"))
            .and(query_param("smart_format", "true"))
            .and(header("authorization", "Token sk-test"))
            .and(header("content-type", "audio/wav"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "metadata": {},
                "results": {"channels": [{"alternatives": [
                    {"transcript": "Hello there.", "confidence": 0.99}
                ]}]}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let c = cfg(&server);
        let text = tokio::task::spawn_blocking(move || {
            let _vault = tools::secrets::test_override(Arc::new(Vault));
            let key = api_key(&c).unwrap();
            transcribe_with(&c, key, &[0.0; 16_000], Duration::from_secs(5))
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(text, "Hello there.");
        let body = &server.received_requests().await.unwrap()[0].body;
        assert_eq!(&body[..4], b"RIFF");
        assert_eq!(body.len(), 44 + 32_000);
    }

    #[tokio::test]
    async fn tts_streams_aura_linear16_at_24k() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/speak"))
            .and(query_param("model", "aura-2-thalia-en"))
            .and(query_param("encoding", "linear16"))
            .and(query_param("sample_rate", "24000"))
            .and(query_param("container", "none"))
            .and(header("authorization", "Token sk-test"))
            .and(body_json(serde_json::json!({"text": "One."})))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(s16(&[-16384; 2400])))
            .expect(1)
            .mount(&server)
            .await;
        let synth = CloudSynth::with(cfg(&server), Some("sk-test".into()));
        let pcm = tokio::task::spawn_blocking(move || collect(&synth, "One.").unwrap())
            .await
            .unwrap();
        assert_eq!(pcm.len(), 2400);
        assert!(pcm.iter().all(|&s| (s + 0.5).abs() < 1e-6));
    }

    #[tokio::test]
    async fn refused_key_names_the_vault_secret_and_quota_says_so() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/listen"))
            .respond_with(
                ResponseTemplate::new(401).set_body_string("{\"err_code\":\"INVALID_AUTH\"}"),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/speak"))
            .respond_with(ResponseTemplate::new(429).set_body_string("slow down"))
            .mount(&server)
            .await;
        let c = cfg(&server);
        let (stt, tts) = tokio::task::spawn_blocking(move || {
            let stt = transcribe_with(
                &c,
                Some("sk-test".into()),
                &[0.0; 160],
                Duration::from_secs(5),
            )
            .unwrap_err();
            let tts = CloudSynth::with(c, Some("sk-test".into()))
                .stream("Hi.", "v")
                .err()
                .map(|e| format!("{e:#}"));
            (format!("{stt:#}"), tts.expect("refused"))
        })
        .await
        .unwrap();
        assert!(
            stt.contains("401") && stt.contains("`test.key`") && !stt.contains("sk-test"),
            "{stt}"
        );
        assert!(tts.contains("429") && tts.contains("rate limited"), "{tts}");
    }

    /// `DEEPGRAM_API_KEY` holds a real key.
    #[tokio::test]
    #[ignore = "network: needs DEEPGRAM_API_KEY"]
    async fn live_round_trip() {
        let Ok(key) = std::env::var("DEEPGRAM_API_KEY") else {
            return;
        };
        let c = CloudSpeech {
            provider: Provider::Deepgram,
            ..CloudSpeech::default()
        };
        let text = tokio::task::spawn_blocking(move || {
            let synth = CloudSynth::with(c.clone(), Some(key.clone()));
            let pcm = collect(&synth, "The quick brown fox.").unwrap();
            assert!(pcm.len() > SAMPLE_RATE as usize / 2);
            let pcm16k = crate::stt::resample(pcm, SAMPLE_RATE, STT_RATE).unwrap();
            transcribe_with(&c, Some(key), &pcm16k, Duration::from_secs(30)).unwrap()
        })
        .await
        .unwrap();
        assert!(text.to_lowercase().contains("fox"), "{text}");
    }
}
