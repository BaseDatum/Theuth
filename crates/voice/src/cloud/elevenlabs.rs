//! `provider: elevenlabs` — `POST {base}/text-to-speech/{voice}/stream?output_format=pcm_24000`
//! (JSON in, raw 16-bit 24 kHz streamed out, so [`super::pump`] plays it as it arrives) and
//! Scribe `POST {base}/speech-to-text` (multipart, a 16 kHz WAV). The key goes in `xi-api-key`.

use std::time::Duration;

use super::openai::{multipart, wav16};
use super::{Backend, CloudSpeech, Decoder, STT_RATE, Tx};

/// `provider: elevenlabs`.
pub(super) struct ElevenLabs;

/// Lowest-latency multilingual model.
const TTS_MODEL: &str = "eleven_flash_v2_5";
/// "George", a premade voice every account has.
const VOICE: &str = "JBFqnCBsd6RMkjVDRZzb";
const STT_MODEL: &str = "scribe_v1";

#[derive(serde::Deserialize)]
struct ScribeReply {
    text: String,
}

#[async_trait::async_trait]
impl Backend for ElevenLabs {
    fn default_base_url(&self) -> &'static str {
        "https://api.elevenlabs.io/v1"
    }

    async fn transcribe(
        &self,
        cfg: &CloudSpeech,
        key: Option<&str>,
        pcm16k: &[f32],
        wait: Duration,
    ) -> anyhow::Result<String> {
        let url = cfg.endpoint("speech-to-text");
        let model = cfg.stt_model_or(STT_MODEL);
        let boundary = format!("theuth-{}", uuid::Uuid::now_v7().simple());
        // Dictation wants words, not "(laughs)".
        let body = multipart(
            &boundary,
            &[("model_id", model), ("tag_audio_events", "false")],
            &wav16(pcm16k),
        );
        tracing::info!(url = %url, model = %model, audio_ms = pcm16k.len() as u64 * 1000 / u64::from(STT_RATE), "voice: cloud stt request");
        let mut req = super::http()
            .post(&url)
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .timeout(wait)
            .body(body);
        if let Some(k) = key {
            req = req.header("xi-api-key", k);
        }
        let bytes = super::checked(cfg, req.send().await?)
            .await?
            .bytes()
            .await?;
        Ok(serde_json::from_slice::<ScribeReply>(&bytes)?.text)
    }

    async fn speak(
        &self,
        cfg: &CloudSpeech,
        key: Option<&str>,
        input: &str,
        tx: &Tx,
    ) -> anyhow::Result<bool> {
        let voice = cfg.tts_voice_or(VOICE);
        anyhow::ensure!(
            voice.chars().all(|c| c.is_ascii_alphanumeric()),
            "`{voice}` is not an ElevenLabs voice id"
        );
        let model = cfg.tts_model_or(TTS_MODEL);
        let url = cfg.endpoint(&format!("text-to-speech/{voice}/stream"));
        tracing::info!(url = %url, model = %model, chars = input.chars().count(), "voice: cloud tts request");
        let body = serde_json::json!({ "text": input, "model_id": model });
        let mut req = super::http()
            .post(&url)
            .query(&[("output_format", "pcm_24000")])
            .json(&body);
        if let Some(k) = key {
            req = req.header("xi-api-key", k);
        }
        let resp = super::checked(cfg, req.send().await?).await?;
        super::pump(resp, Decoder::new(), tx).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use wiremock::matchers::{body_partial_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::tests::{Vault, collect, s16};
    use super::super::*;
    use super::*;

    /// Model, voice and key name left at the `openai` defaults: ElevenLabs' own apply.
    fn cfg(server: &MockServer) -> CloudSpeech {
        CloudSpeech {
            provider: Provider::Elevenlabs,
            base_url: format!("{}/v1", server.uri()),
            api_key_secret: "test.key".into(),
            ..CloudSpeech::default()
        }
    }

    #[tokio::test]
    async fn tts_streams_pcm_24000_with_flash_and_the_default_voice() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/text-to-speech/{VOICE}/stream")))
            .and(query_param("output_format", "pcm_24000"))
            .and(header("xi-api-key", "sk-test"))
            .and(body_partial_json(
                serde_json::json!({"model_id": "eleven_flash_v2_5"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(s16(&[16384; 2400])))
            .expect(2)
            .mount(&server)
            .await;
        let synth = CloudSynth::with(cfg(&server), Some("sk-test".into()));
        let pcm = tokio::task::spawn_blocking(move || {
            collect(&synth, "First sentence. Second one!").unwrap()
        })
        .await
        .unwrap();
        assert_eq!(pcm.len(), 4800);
        assert!(pcm.iter().all(|&s| (s - 0.5).abs() < 1e-6));
    }

    #[tokio::test]
    async fn stt_posts_a_wav_to_scribe_with_the_vault_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/speech-to-text"))
            .and(header("xi-api-key", "sk-test"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"text": " Hello there. ", "words": []})),
            )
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
        let has = |needle: &[u8]| body.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"name=\"model_id\"\r\n\r\nscribe_v1\r\n"));
        assert!(has(b"filename=\"audio.wav\""));
    }

    #[tokio::test]
    async fn refused_key_names_the_vault_secret_not_the_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_string("{\"detail\":{\"status\":\"invalid_api_key\"}}"),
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
        for line in [tts, stt] {
            assert!(
                line.contains("401") && line.contains("`test.key`") && !line.contains("sk-test"),
                "{line}"
            );
        }
    }

    /// `ELEVENLABS_API_KEY` holds a real key.
    #[tokio::test]
    #[ignore = "network: needs ELEVENLABS_API_KEY"]
    async fn live_round_trip() {
        let Ok(key) = std::env::var("ELEVENLABS_API_KEY") else {
            return;
        };
        let c = CloudSpeech {
            provider: Provider::Elevenlabs,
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
