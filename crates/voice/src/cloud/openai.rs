//! `provider: openai` — any OpenAI-compatible API: `POST {base}/audio/transcriptions`
//! (multipart, a 16 kHz WAV) and `POST {base}/audio/speech` (JSON in, `pcm` or `wav` out,
//! streamed). Covers OpenAI, Groq and local servers such as oMLX on :8080.

use std::time::Duration;

use super::{Backend, CloudSpeech, Decoder, STT_RATE, Tx, snippet};

/// `provider: openai`.
pub(super) struct OpenAi;

#[derive(serde::Deserialize)]
struct TranscriptionReply {
    text: String,
}

#[async_trait::async_trait]
impl Backend for OpenAi {
    fn default_base_url(&self) -> &'static str {
        "https://api.openai.com/v1"
    }

    async fn transcribe(
        &self,
        cfg: &CloudSpeech,
        key: Option<&str>,
        pcm16k: &[f32],
        wait: Duration,
    ) -> anyhow::Result<String> {
        let url = cfg.endpoint("audio/transcriptions");
        let boundary = format!("theuth-{}", uuid::Uuid::now_v7().simple());
        let body = multipart(
            &boundary,
            &[("model", &cfg.stt_model), ("response_format", "json")],
            &wav16(pcm16k),
        );
        tracing::info!(url = %url, model = %cfg.stt_model, audio_ms = pcm16k.len() as u64 * 1000 / u64::from(STT_RATE), "voice: cloud stt request");
        let mut req = super::http()
            .post(&url)
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .timeout(wait)
            .body(body);
        if let Some(k) = key {
            req = req.bearer_auth(k);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        anyhow::ensure!(status.is_success(), "{status}: {}", snippet(&bytes));
        Ok(serde_json::from_slice::<TranscriptionReply>(&bytes)?.text)
    }

    async fn speak(
        &self,
        cfg: &CloudSpeech,
        key: Option<&str>,
        input: &str,
        tx: &Tx,
    ) -> anyhow::Result<bool> {
        let url = cfg.endpoint("audio/speech");
        tracing::info!(
            url = %url,
            model = %cfg.tts_model,
            voice = %cfg.tts_voice,
            chars = input.chars().count(),
            "voice: cloud tts request"
        );
        let body = serde_json::json!({
            "model": cfg.tts_model,
            "input": input,
            "voice": cfg.tts_voice,
            "response_format": cfg.tts_format.as_str(),
        });
        let mut req = super::http().post(&url).json(&body);
        if let Some(k) = key {
            req = req.bearer_auth(k);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            let b = resp.bytes().await.unwrap_or_default();
            anyhow::bail!("{status}: {}", snippet(&b));
        }
        super::pump(resp, Decoder::new(), tx).await
    }
}

/// 16 kHz mono `pcm` as a 16-bit WAV file.
pub(super) fn wav16(pcm: &[f32]) -> Vec<u8> {
    let data = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&STT_RATE.to_le_bytes());
    out.extend_from_slice(&(STT_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for s in pcm {
        out.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    out
}

/// `multipart/form-data` body: text `fields`, then `file` as `audio.wav`.
fn multipart(boundary: &str, fields: &[(&str, &str)], file: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(file.len() + 512);
    for (k, v) in fields {
        out.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    out.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(file);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::tests::{Vault, collect, s16};
    use super::super::*;
    use super::*;

    fn cfg(server: &MockServer) -> CloudSpeech {
        CloudSpeech {
            provider: Provider::Openai,
            base_url: format!("{}/v1/", server.uri()),
            stt_model: "whisper-large-v3-turbo".into(),
            tts_model: "tts-1".into(),
            tts_voice: "nova".into(),
            tts_format: TtsFormat::Pcm,
            api_key_secret: "test.key".into(),
        }
    }

    #[tokio::test]
    async fn stt_posts_wav_multipart_with_the_vault_key() {
        let server = MockServer::start().await;
        // The WAV is not UTF-8: match on path and key, then read the body back.
        Mock::given(method("POST"))
            .and(path("/v1/audio/transcriptions"))
            .and(header("authorization", "Bearer sk-test"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"text": " Hello there. "})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let c = cfg(&server);
        let text = tokio::task::spawn_blocking(move || {
            let _vault = tools::secrets::test_override(Arc::new(Vault));
            let key = api_key(&c).unwrap();
            assert_eq!(key_state(&c), KeyState::Present);
            transcribe_with(&c, key, &[0.0; 16_000], Duration::from_secs(5))
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(text, "Hello there.");
        let body = &server.received_requests().await.unwrap()[0].body;
        let has = |needle: &[u8]| body.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"name=\"model\"\r\n\r\nwhisper-large-v3-turbo\r\n"));
        assert!(has(b"name=\"response_format\"\r\n\r\njson\r\n"));
        assert!(has(
            b"filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF"
        ));
        // 1 s of 16 kHz 16-bit mono.
        assert!(has(&32_000u32.to_le_bytes()));
    }

    #[tokio::test]
    async fn stt_missing_key_or_refusal_keeps_the_local_text() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(401).set_body_string("{\"error\":\"bad key\"}"))
            .mount(&server)
            .await;
        let mut c = cfg(&server);
        c.api_key_secret = "absent.key".into();
        let missing = c.clone();
        let (err, state) = tokio::task::spawn_blocking(move || {
            let _vault = tools::secrets::test_override(Arc::new(Vault));
            (api_key(&missing).unwrap_err(), key_state(&missing))
        })
        .await
        .unwrap();
        assert_eq!(state, KeyState::Missing);
        let line = format!("{err:#}");
        assert!(
            line.contains("absent.key") && !line.contains('\n'),
            "{line}"
        );
        // A refused request: `final_text` keeps the streaming (local) text.
        c.api_key_secret = String::new();
        struct Pinned(CloudSpeech);
        impl Whole for Pinned {
            fn transcribe(&self, pcm: &[f32], d: Duration) -> anyhow::Result<String> {
                transcribe_with(&self.0, None, pcm, d)
            }
        }
        let text = tokio::task::spawn_blocking(move || {
            crate::mlx::final_text(Some(&Pinned(c)), &[0.0; 1600], "local text".into())
        })
        .await
        .unwrap();
        assert_eq!(text, "local text");
    }

    #[tokio::test]
    async fn tts_streams_24k_pcm_in_sentence_pieces() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/audio/speech"))
            .and(header("authorization", "Bearer sk-test"))
            .and(body_partial_json(serde_json::json!({
                "model": "tts-1", "voice": "nova", "response_format": "pcm"
            })))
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
    async fn tts_wav_answer_is_resampled_to_24k() {
        let server = MockServer::start().await;
        let mut wav = wav16(&[0.25; 16_000]);
        wav.truncate(44 + 32_000);
        Mock::given(method("POST"))
            .and(path("/v1/audio/speech"))
            .and(body_partial_json(
                serde_json::json!({"response_format": "wav"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(wav))
            .mount(&server)
            .await;
        let mut c = cfg(&server);
        c.tts_format = TtsFormat::Wav;
        let synth = CloudSynth::with(c, None);
        let pcm = tokio::task::spawn_blocking(move || collect(&synth, "One.").unwrap())
            .await
            .unwrap();
        // One second at 16 kHz → about one second at 24 kHz.
        assert!((23_000..=25_000).contains(&pcm.len()), "{}", pcm.len());
    }

    #[tokio::test]
    async fn tts_refusal_falls_back_to_the_local_voice() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/audio/speech"))
            .respond_with(ResponseTemplate::new(500).set_body_string("overloaded"))
            .mount(&server)
            .await;
        struct Local;
        impl Synthesizer for Local {
            fn stream(&self, _: &str, _: &str) -> anyhow::Result<Pcm> {
                Ok(Box::new(std::iter::once(Ok(vec![0.0; 1920]))))
            }
        }
        let c = cfg(&server);
        let (fallback, alone) = tokio::task::spawn_blocking(move || {
            let with_local = Fallback {
                cloud: CloudSynth::with(c.clone(), None),
                local: Some(Arc::new(Local)),
            };
            let fallback: Vec<_> = with_local.stream("Hi.", "v").unwrap().collect();
            let alone = CloudSynth::with(c, None)
                .stream("Hi.", "v")
                .err()
                .map(|e| format!("{e:#}"));
            (fallback.len(), alone)
        })
        .await
        .unwrap();
        assert_eq!(fallback, 1);
        let alone = alone.expect("refused");
        assert!(
            alone.contains("500") && alone.contains("overloaded"),
            "{alone}"
        );
    }

    /// Live check against the real provider: `THEUTH_CLOUD_SPEECH_KEY` holds the key,
    /// `THEUTH_CLOUD_SPEECH_BASE` the base URL (default OpenAI).
    #[tokio::test]
    #[ignore = "network: needs THEUTH_CLOUD_SPEECH_KEY"]
    async fn live_round_trip() {
        let Ok(key) = std::env::var("THEUTH_CLOUD_SPEECH_KEY") else {
            return;
        };
        let mut c = CloudSpeech::default();
        if let Ok(base) = std::env::var("THEUTH_CLOUD_SPEECH_BASE") {
            c.base_url = base;
        }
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
