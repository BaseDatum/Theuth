//! Cloud speech: a hosted STT/TTS provider behind the local seams. `voice.stt_engine: cloud`
//! makes [`CloudStt`] the [`Whole`] engine (talk and dictation finals) and sends voice notes to
//! the provider; `voice.tts_engine: cloud` puts [`CloudSynth`] behind `speak` and clips.
//!
//! Providers are a registry: [`Provider`] (`voice.cloud.provider`) names one, [`backend`] maps it
//! to a [`Backend`] — one module per provider (`openai.rs`: any OpenAI-compatible API — OpenAI,
//! Groq, oMLX on :8080; `elevenlabs.rs`, `fish.rs`, `deepgram.rs`, `cartesia.rs`). A new
//! provider is a module with a `Backend` impl, a `Provider` variant and one `backend` arm; key
//! lookup, the blocking bridge, sentence pieces, PCM decoding, status mapping, fallback and
//! status are shared here. Model, voice and key-name fields left empty or at the `openai`
//! defaults mean the chosen provider's own defaults, so switching provider never sends an OpenAI
//! model name — or the OpenAI key — to another host.
//!
//! Opt-in and off by default (the owner, 2026-12-05): audio leaves the machine only while one
//! of the two engines says `cloud`, and Settings › Voice says so. Streaming partials and barge-in
//! stay on the local Nemotron model. The key is a vault name (`voice.cloud.api_key_secret`),
//! read per request and never logged; an empty name sends no key (local servers). A missing key
//! or a failed request logs one line and the local engine answers instead.

mod cartesia;
mod deepgram;
mod elevenlabs;
mod fish;
mod openai;

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::mlx::Whole;
use crate::speak::{Pcm, SAMPLE_RATE, Synthesizer};

/// Rate of the audio [`CloudStt`] uploads (the local engines' rate too).
const STT_RATE: u32 = 16_000;
/// Later requests of one utterance carry sentences up to about this many characters; the first
/// carries one sentence, so the first audio does not wait for the whole reply.
const PIECE_CHARS: usize = 1_000;
/// A voice-note piece waits this long for the provider.
const CLIP_WAIT: Duration = Duration::from_secs(120);

/// `voice.cloud.provider`: which [`Backend`] serves cloud speech.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// Any OpenAI-compatible API: OpenAI, Groq, local servers (oMLX).
    #[default]
    Openai,
    /// ElevenLabs: streamed TTS, Scribe STT.
    Elevenlabs,
    /// Fish Audio: TTS.
    Fish,
    /// Deepgram: Nova STT, Aura TTS.
    Deepgram,
    /// Cartesia: Sonic TTS.
    Cartesia,
}

impl Provider {
    /// The config name (`voice.cloud.provider`).
    fn as_str(self) -> &'static str {
        match self {
            Provider::Openai => "openai",
            Provider::Elevenlabs => "elevenlabs",
            Provider::Fish => "fish",
            Provider::Deepgram => "deepgram",
            Provider::Cartesia => "cartesia",
        }
    }
}

/// `voice.cloud` defaults (the `openai` provider's). Another provider reads a field still at
/// one of these as "use your own default".
const OPENAI_STT_MODEL: &str = "gpt-4o-mini-transcribe";
const OPENAI_TTS_MODEL: &str = "gpt-4o-mini-tts";
const OPENAI_TTS_VOICE: &str = "alloy";
const OPENAI_KEY: &str = "openai.api_key";

/// Where audio goes to [`Backend::speak`]: 24 kHz mono f32 chunks, in order.
type Tx = tokio::sync::mpsc::Sender<anyhow::Result<Vec<f32>>>;

/// One cloud provider. Both calls run on the cloud runtime; the shared code bridges them to
/// the blocking speak, clip and STT paths.
#[async_trait::async_trait]
trait Backend: Send + Sync {
    /// API root when `voice.cloud.base_url` is empty.
    fn default_base_url(&self) -> &'static str;
    /// Longest text one [`Backend::speak`] takes.
    fn max_input(&self) -> usize {
        4_000
    }
    /// 16 kHz mono `pcm16k` → text, within `wait`. Logs the request (never the key).
    async fn transcribe(
        &self,
        cfg: &CloudSpeech,
        key: Option<&str>,
        pcm16k: &[f32],
        wait: Duration,
    ) -> anyhow::Result<String>;
    /// `input` → 24 kHz mono audio on `tx` as it arrives (see [`pump`], [`Decoder`]).
    /// `Ok(false)`: the reader is gone (barge-in, `Stop`); stop downloading.
    async fn speak(
        &self,
        cfg: &CloudSpeech,
        key: Option<&str>,
        input: &str,
        tx: &Tx,
    ) -> anyhow::Result<bool>;
}

/// The registry.
fn backend(p: Provider) -> &'static dyn Backend {
    match p {
        Provider::Openai => &openai::OpenAi,
        Provider::Elevenlabs => &elevenlabs::ElevenLabs,
        Provider::Fish => &fish::Fish,
        Provider::Deepgram => &deepgram::Deepgram,
        Provider::Cartesia => &cartesia::Cartesia,
    }
}

/// `voice.cloud`: the provider and what to ask it for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(default)]
pub struct CloudSpeech {
    /// Which provider.
    pub provider: Provider,
    /// API root up to the version segment (`https://api.groq.com/openai/v1`,
    /// `http://localhost:8080/v1`); empty = the provider's own.
    pub base_url: String,
    /// Transcription model.
    pub stt_model: String,
    /// Speech model.
    pub tts_model: String,
    /// Provider voice; every reply and clip speaks in it.
    pub tts_voice: String,
    /// Audio format asked of the speech endpoint.
    pub tts_format: TtsFormat,
    /// Vault secret name holding the API key; empty sends no key.
    pub api_key_secret: String,
}

impl Default for CloudSpeech {
    fn default() -> Self {
        Self {
            provider: Provider::Openai,
            base_url: String::new(),
            stt_model: OPENAI_STT_MODEL.into(),
            tts_model: OPENAI_TTS_MODEL.into(),
            tts_voice: OPENAI_TTS_VOICE.into(),
            tts_format: TtsFormat::Pcm,
            api_key_secret: OPENAI_KEY.into(),
        }
    }
}

impl CloudSpeech {
    /// `base_url` (or the provider's) without a trailing `/`.
    fn base(&self) -> &str {
        match self.base_url.trim() {
            "" => backend(self.provider).default_base_url(),
            b => b.trim_end_matches('/'),
        }
    }

    /// `<base>/<path>`.
    fn endpoint(&self, path: &str) -> String {
        format!("{}/{path}", self.base())
    }

    /// The host audio goes to.
    fn host(&self) -> String {
        host(self.base())
    }

    /// `stt_model`, or `own` when it is empty or still the `openai` default.
    fn stt_model_or<'a>(&'a self, own: &'a str) -> &'a str {
        own_unless_set(&self.stt_model, OPENAI_STT_MODEL, own)
    }

    /// `tts_model`, or `own` when it is empty or still the `openai` default.
    fn tts_model_or<'a>(&'a self, own: &'a str) -> &'a str {
        own_unless_set(&self.tts_model, OPENAI_TTS_MODEL, own)
    }

    /// `tts_voice`, or `own` when it is empty or still the `openai` default.
    fn tts_voice_or<'a>(&'a self, own: &'a str) -> &'a str {
        own_unless_set(&self.tts_voice, OPENAI_TTS_VOICE, own)
    }

    /// The vault name the key is read from: `api_key_secret`, except that the `openai` default
    /// under another provider means `<provider>.api_key` (the OpenAI key never goes elsewhere).
    fn key_name(&self) -> std::borrow::Cow<'_, str> {
        let name = self.api_key_secret.trim();
        if self.provider != Provider::Openai && name == OPENAI_KEY {
            format!("{}.api_key", self.provider.as_str()).into()
        } else {
            name.into()
        }
    }
}

/// `field` (trimmed), or `own` when it is empty or `stock` (the field was never set for this
/// provider).
fn own_unless_set<'a>(field: &'a str, stock: &str, own: &'a str) -> &'a str {
    match field.trim() {
        "" => own,
        f if f == stock => own,
        f => f,
    }
}

/// What `/audio/speech` is asked to return. Either way a WAV answer (`RIFF`) is recognized.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TtsFormat {
    /// Raw 16-bit little-endian mono at 24 kHz (OpenAI's `pcm`): streams straight to the speaker.
    #[default]
    Pcm,
    /// 16-bit mono WAV at any rate (Groq and servers without `pcm`); resampled to 24 kHz.
    Wav,
}

impl TtsFormat {
    fn as_str(self) -> &'static str {
        match self {
            TtsFormat::Pcm => "pcm",
            TtsFormat::Wav => "wav",
        }
    }
}

/// `voice.tts_engine`: who speaks replies and renders clips.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TtsEngine {
    /// Pocket TTS in-process.
    #[default]
    Local,
    /// The `voice.cloud` provider's `/audio/speech`.
    Cloud,
}

/// Whether the configured key can be read (never its value).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum KeyState {
    /// `api_key_secret` is empty: requests carry no key.
    NotNeeded,
    /// The vault holds the name.
    Present,
    /// The vault does not hold the name: cloud requests fall back to local.
    Missing,
    /// No vault in this process to ask.
    Unknown,
}

/// Cloud speech as Settings › Voice shows it (`voice_mlx_status.cloud`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CloudStatus {
    /// `voice.tts_engine` in effect.
    pub tts_engine: TtsEngine,
    /// `voice.cloud` in effect.
    pub config: CloudSpeech,
    /// Host audio goes to (`api.openai.com`), for the "audio leaves this machine" line.
    pub host: String,
    /// The key's state.
    pub key: KeyState,
}

struct State {
    cfg: CloudSpeech,
    tts: TtsEngine,
}

static STATE: LazyLock<RwLock<State>> = LazyLock::new(|| {
    RwLock::new(State {
        cfg: CloudSpeech::default(),
        tts: TtsEngine::default(),
    })
});

/// Apply `voice.cloud` and `voice.tts_engine` (plugin start).
pub fn configure(cfg: CloudSpeech, tts: TtsEngine) {
    *STATE.write() = State { cfg, tts };
}

/// `set_cloud_speech`: the next request uses `cfg`.
pub fn set_config(cfg: CloudSpeech) {
    STATE.write().cfg = cfg;
}

/// `set_tts_engine`: the next utterance or clip uses `tts`.
pub fn set_tts_engine(tts: TtsEngine) {
    STATE.write().tts = tts;
}

/// `voice.cloud` in effect.
pub fn config() -> CloudSpeech {
    STATE.read().cfg.clone()
}

/// `voice.tts_engine` in effect.
pub fn tts_engine() -> TtsEngine {
    STATE.read().tts
}

/// [`CloudStatus`] now.
pub fn status() -> CloudStatus {
    let (cfg, tts) = {
        let s = STATE.read();
        (s.cfg.clone(), s.tts)
    };
    CloudStatus {
        tts_engine: tts,
        host: cfg.host(),
        key: key_state(&cfg),
        config: cfg,
    }
}

/// `https://api.openai.com/v1` → `api.openai.com`.
pub fn host(base_url: &str) -> String {
    let rest = base_url
        .split_once("://")
        .map_or(base_url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or_default().to_owned()
}

fn key_state(cfg: &CloudSpeech) -> KeyState {
    let name = cfg.key_name();
    let name = name.trim();
    if name.is_empty() {
        return KeyState::NotNeeded;
    }
    match tools::secrets::has_secret(name, 0) {
        Some(true) => KeyState::Present,
        Some(false) => KeyState::Missing,
        None => KeyState::Unknown,
    }
}

/// The key `cfg` names, read from the vault; `None` when no name is configured.
fn api_key(cfg: &CloudSpeech) -> anyhow::Result<Option<String>> {
    let name = cfg.key_name();
    let name = name.trim();
    if name.is_empty() {
        return Ok(None);
    }
    anyhow::ensure!(
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')),
        "`{name}` is not a vault secret name"
    );
    let mut v = serde_json::Value::String(format!("{{{{secret:{name}}}}}"));
    match tools::secrets::expand(&mut v) {
        Ok(n) if n > 0 => Ok(v.as_str().map(str::to_owned)),
        Ok(_) => anyhow::bail!("no vault in this process to read `{name}` from"),
        Err(e) => anyhow::bail!("vault secret `{name}`: {e}"),
    }
}

/// Requests run here; the callers (blocking threads of the speak, clip and STT paths) wait on a
/// channel, so no caller needs to be inside a runtime.
static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("voice-cloud")
        .enable_all()
        .build()
        .expect("voice-cloud runtime")
});

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .build()
        .expect("voice-cloud HTTP client")
});

/// The shared client (connect 10 s, read 30 s).
fn http() -> &'static reqwest::Client {
    &HTTP
}

/// Stream `resp`'s body through `dec` to `tx`; `Ok(false)` as soon as the reader is gone.
async fn pump(mut resp: reqwest::Response, mut dec: Decoder, tx: &Tx) -> anyhow::Result<bool> {
    loop {
        let chunk = tokio::select! {
            _ = tx.closed() => return Ok(false),
            c = resp.chunk() => c?,
        };
        let Some(bytes) = chunk else { break };
        let pcm = dec.push(&bytes)?;
        if !pcm.is_empty() && tx.send(Ok(pcm)).await.is_err() {
            return Ok(false);
        }
    }
    let tail = dec.finish()?;
    Ok(tail.is_empty() || tx.send(Ok(tail)).await.is_ok())
}

/// `resp` when it succeeded; otherwise one line with its status, what that status means for
/// cloud speech (a refused key names its vault secret, never the key) and the body's start.
async fn checked(cfg: &CloudSpeech, resp: reqwest::Response) -> anyhow::Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.bytes().await.unwrap_or_default();
    let why = match status.as_u16() {
        401 | 403 => match cfg.key_name().trim() {
            "" => "the provider wants a key; name its vault secret in voice.cloud.api_key_secret"
                .to_owned(),
            name => format!("the provider refused the key in vault secret `{name}`"),
        },
        402 | 429 => "rate limited or out of credit".to_owned(),
        400 | 404 | 422 => "the provider rejected the request (model or voice?)".to_owned(),
        _ => {
            anyhow::bail!("{status}: {}", snippet(&body));
        }
    };
    anyhow::bail!("{status}: {why}: {}", snippet(&body))
}

/// The start of an error body, for the one log line.
fn snippet(body: &[u8]) -> String {
    let s = String::from_utf8_lossy(body);
    let s = s.trim();
    match s.char_indices().nth(200) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// Run `fut` on [`RT`] and wait at most `wait` for it, from a blocking thread.
fn block<T: Send + 'static>(
    fut: impl Future<Output = anyhow::Result<T>> + Send + 'static,
    wait: Duration,
) -> anyhow::Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let task = RT.spawn(async move {
        let _ = tx.send(fut.await);
    });
    match rx.recv_timeout(wait) {
        Ok(r) => r,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            task.abort();
            anyhow::bail!("no answer within {wait:?}")
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            anyhow::bail!("the request task ended without an answer")
        }
    }
}

// ---- STT ----------------------------------------------------------------------------------

/// `pcm16k` (16 kHz mono) → text through `cfg.provider`, within `wait`.
fn transcribe_with(
    cfg: &CloudSpeech,
    key: Option<String>,
    pcm16k: &[f32],
    wait: Duration,
) -> anyhow::Result<String> {
    let t = Instant::now();
    let (c, pcm) = (cfg.clone(), pcm16k.to_vec());
    let text = block(
        async move {
            backend(c.provider)
                .transcribe(&c, key.as_deref(), &pcm, wait)
                .await
        },
        wait + Duration::from_secs(1),
    )
    .map_err(|e| e.context(format!("cloud stt ({})", cfg.host())))?;
    tracing::info!(
        "voice: cloud stt answered in {:?} for {} ms of audio",
        t.elapsed(),
        pcm16k.len() as u64 * 1000 / u64::from(STT_RATE)
    );
    Ok(text.trim().to_owned())
}

/// [`transcribe_with`] on the configuration and key in effect.
fn transcribe(pcm16k: &[f32], wait: Duration) -> anyhow::Result<String> {
    let cfg = config();
    let key = api_key(&cfg)?;
    transcribe_with(&cfg, key, pcm16k, wait)
}

/// One piece (≤ [`crate::stt::PIECE`]) of a voice note.
pub(crate) fn transcribe_clip(pcm16k: &[f32]) -> anyhow::Result<String> {
    transcribe(pcm16k, CLIP_WAIT)
}

/// `voice.stt_engine: cloud` for live finals: every call reads the configuration in effect, so
/// `set_cloud_speech` applies to the next utterance. A failure (no key, a refused request, a
/// deadline) keeps the streaming text ([`crate::mlx::final_text`] logs the one line).
pub struct CloudStt;

impl Whole for CloudStt {
    fn transcribe(&self, pcm16k: &[f32], deadline: Duration) -> anyhow::Result<String> {
        transcribe(pcm16k, deadline)
    }
}

// ---- TTS ----------------------------------------------------------------------------------

/// `spoken` split for the speech endpoint: the first sentence alone (first audio sooner), then
/// sentences joined up to [`PIECE_CHARS`]; nothing longer than `max` bytes.
fn pieces(spoken: &str, max: usize) -> Vec<String> {
    let mut sentences: Vec<&str> = Vec::new();
    let mut start = 0;
    let mut chars = spoken.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let end = matches!(c, '.' | '!' | '?' | '\n')
            && chars.peek().is_none_or(|(_, n)| n.is_whitespace());
        if end {
            let e = i + c.len_utf8();
            sentences.push(&spoken[start..e]);
            start = e;
        }
    }
    sentences.push(&spoken[start..]);
    let mut out: Vec<String> = Vec::new();
    for s in sentences
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut s = s;
        while s.len() > max {
            let mut cut = max;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            let cut = s[..cut].rfind(' ').filter(|&c| c > 0).unwrap_or(cut);
            out.push(s[..cut].trim().to_owned());
            s = s[cut..].trim_start();
        }
        let n = out.len();
        match out.last_mut() {
            Some(last) if n > 1 && last.len() + 1 + s.len() <= PIECE_CHARS => {
                last.push(' ');
                last.push_str(s);
            }
            _ => out.push(s.to_owned()),
        }
    }
    out
}

/// `/audio/speech` bytes → 24 kHz f32. Raw 16-bit LE at 24 kHz, or a WAV (`RIFF`) of 16-bit mono
/// at any rate; a WAV at another rate is collected and resampled at the end.
struct Decoder {
    /// Bytes before the format is known (the WAV header).
    head: Vec<u8>,
    /// `Some(rate)` once the format is known.
    rate: Option<u32>,
    /// The odd byte of a sample split across chunks.
    carry: Option<u8>,
    /// Samples of a WAV not at [`SAMPLE_RATE`].
    whole: Vec<f32>,
}

impl Decoder {
    fn new() -> Self {
        Self {
            head: Vec::new(),
            rate: None,
            carry: None,
            whole: Vec::new(),
        }
    }

    fn push(&mut self, bytes: &[u8]) -> anyhow::Result<Vec<f32>> {
        if self.rate.is_some() {
            return Ok(self.samples(bytes));
        }
        self.head.extend_from_slice(bytes);
        if self.head.len() < 4 {
            return Ok(Vec::new());
        }
        if &self.head[..4] != b"RIFF" {
            self.rate = Some(SAMPLE_RATE);
            let head = std::mem::take(&mut self.head);
            return Ok(self.samples(&head));
        }
        let Some((rate, data)) = wav_header(&self.head)? else {
            return Ok(Vec::new());
        };
        self.rate = Some(rate);
        let head = std::mem::take(&mut self.head);
        Ok(self.samples(&head[data..]))
    }

    /// 16-bit LE `bytes` → samples (or into `whole` for a WAV to resample).
    fn samples(&mut self, bytes: &[u8]) -> Vec<f32> {
        let mut out = Vec::with_capacity(bytes.len() / 2 + 1);
        let mut rest = bytes;
        if let Some(lo) = self.carry.take()
            && let Some((&hi, r)) = rest.split_first()
        {
            out.push(f32::from(i16::from_le_bytes([lo, hi])) / 32768.0);
            rest = r;
        }
        let (pairs, tail) = rest.as_chunks::<2>();
        out.extend(
            pairs
                .iter()
                .map(|&p| f32::from(i16::from_le_bytes(p)) / 32768.0),
        );
        self.carry = tail.first().copied();
        if self.rate == Some(SAMPLE_RATE) {
            out
        } else {
            self.whole.extend(out);
            Vec::new()
        }
    }

    /// The rest: a WAV at another rate, resampled.
    fn finish(self) -> anyhow::Result<Vec<f32>> {
        match self.rate {
            None if self.head.is_empty() => Ok(Vec::new()),
            None => anyhow::bail!("the speech answer is not audio this decoder reads"),
            Some(SAMPLE_RATE) => Ok(Vec::new()),
            Some(rate) => crate::stt::resample(self.whole, rate, SAMPLE_RATE),
        }
    }
}

/// `(rate, offset of the samples)` of a 16-bit mono WAV header; `None` until `head` holds the
/// `data` chunk header.
fn wav_header(head: &[u8]) -> anyhow::Result<Option<(u32, usize)>> {
    anyhow::ensure!(
        head.len() < 12 || &head[8..12] == b"WAVE",
        "RIFF answer is not WAVE"
    );
    let mut at = 12;
    let mut fmt: Option<(u16, u32, u16)> = None;
    while head.len() >= at + 8 {
        let id = &head[at..at + 4];
        let size =
            u32::from_le_bytes([head[at + 4], head[at + 5], head[at + 6], head[at + 7]]) as usize;
        if id == b"data" {
            let (channels, rate, bits) =
                fmt.ok_or_else(|| anyhow::anyhow!("WAV data before its fmt chunk"))?;
            anyhow::ensure!(
                channels == 1 && bits == 16,
                "WAV is {channels} channel(s) of {bits}-bit; 16-bit mono expected"
            );
            return Ok(Some((rate, at + 8)));
        }
        if id == b"fmt " {
            if head.len() < at + 8 + 16 {
                return Ok(None);
            }
            let f = &head[at + 8..];
            fmt = Some((
                u16::from_le_bytes([f[2], f[3]]),
                u32::from_le_bytes([f[4], f[5], f[6], f[7]]),
                u16::from_le_bytes([f[14], f[15]]),
            ));
        }
        at += 8 + size + (size & 1);
    }
    Ok(None)
}

/// `voice.tts_engine: cloud`: the provider's speech endpoint as a [`Synthesizer`]. The `voice`
/// argument (a local voice name) is ignored: the provider speaks `voice.cloud.tts_voice`.
pub(crate) struct CloudSynth {
    cfg: CloudSpeech,
    key: Option<String>,
}

impl CloudSynth {
    /// On the configuration in effect; `Err` when its key cannot be read.
    pub(crate) fn new() -> anyhow::Result<CloudSynth> {
        let cfg = config();
        let key = api_key(&cfg)?;
        Ok(CloudSynth { cfg, key })
    }

    #[cfg(test)]
    pub(crate) fn with(cfg: CloudSpeech, key: Option<String>) -> CloudSynth {
        CloudSynth { cfg, key }
    }
}

impl Synthesizer for CloudSynth {
    /// Blocks until the first audio arrives, so a refused request fails here, where
    /// [`Fallback`] can still hand the utterance to the local voice. Dropping the stream drops
    /// the download.
    fn stream(&self, spoken: &str, _voice: &str) -> anyhow::Result<Pcm> {
        let b = backend(self.cfg.provider);
        let pieces = pieces(spoken, b.max_input());
        let (tx, mut rx) = tokio::sync::mpsc::channel::<anyhow::Result<Vec<f32>>>(32);
        let (cfg, key) = (self.cfg.clone(), self.key.clone());
        RT.spawn(async move {
            for input in pieces {
                match b.speak(&cfg, key.as_deref(), &input, &tx).await {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(e) => {
                        let _ = tx
                            .send(Err(e.context(format!("cloud tts ({})", cfg.host()))))
                            .await;
                        return;
                    }
                }
            }
        });
        match rx.blocking_recv() {
            None => Ok(Box::new(std::iter::empty())),
            Some(Err(e)) => Err(e),
            Some(Ok(first)) => Ok(Box::new(
                std::iter::once(Ok(first)).chain(std::iter::from_fn(move || rx.blocking_recv())),
            )),
        }
    }
}

/// The cloud voice, with the local one (when loaded) answering whenever the provider refuses.
struct Fallback {
    cloud: CloudSynth,
    local: Option<Arc<dyn Synthesizer>>,
}

impl Synthesizer for Fallback {
    fn stream(&self, spoken: &str, voice: &str) -> anyhow::Result<Pcm> {
        match (self.cloud.stream(spoken, voice), &self.local) {
            (Ok(pcm), _) => Ok(pcm),
            (Err(e), Some(local)) => {
                tracing::warn!("voice: {e:#}; speaking with the local voice");
                local.stream(spoken, voice)
            }
            (Err(e), None) => Err(e),
        }
    }
}

/// The synthesizer for the next utterance or clip when `voice.tts_engine: cloud`; `None` keeps
/// the local voice (engine `local`, or the key unreadable: one line says why).
pub(crate) fn tts(local: Option<Arc<dyn Synthesizer>>) -> Option<Arc<dyn Synthesizer>> {
    if tts_engine() != TtsEngine::Cloud {
        return None;
    }
    match CloudSynth::new() {
        Ok(cloud) => Some(Arc::new(Fallback { cloud, local })),
        Err(e) => {
            tracing::warn!("voice: cloud tts: {e:#}; speaking with the local voice");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;

    pub(super) fn s16(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    /// Every sample `synth` produces for `text`.
    pub(super) fn collect(synth: &dyn Synthesizer, text: &str) -> anyhow::Result<Vec<f32>> {
        Ok(synth
            .stream(text, "peter_yearsley")?
            .collect::<anyhow::Result<Vec<Vec<f32>>>>()?
            .concat())
    }

    /// Answers `test.key` with `sk-test`; every other name is unknown.
    pub(super) struct Vault;
    impl tools::secrets::Secrets for Vault {
        fn expand(&self, args: &mut serde_json::Value) -> Result<usize, String> {
            match args {
                serde_json::Value::String(s) if s == "{{secret:test.key}}" => {
                    *s = "sk-test".into();
                    Ok(1)
                }
                serde_json::Value::String(s) => Err(format!("unknown secret in {s}")),
                _ => Ok(0),
            }
        }
        fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
            Cow::Borrowed(text)
        }
        fn redact_value(&self, _: &mut serde_json::Value) {}
        fn has_secret(&self, name: &str, _: u8) -> Option<bool> {
            Some(name == "test.key")
        }
    }

    #[test]
    fn pieces_lead_with_one_sentence_and_cap_length() {
        assert_eq!(
            pieces("Hi there. How are you? Fine.\nBye", 4_000),
            ["Hi there.", "How are you? Fine. Bye"]
        );
        assert_eq!(pieces("v1.2 is out.", 4_000), ["v1.2 is out."]);
        let long = "word ".repeat(2_000);
        let p = pieces(&long, 4_000);
        assert!(p.iter().all(|p| p.len() <= 4_000));
        assert_eq!(p.join(" ").split_whitespace().count(), 2_000);
        assert!(pieces("  ", 4_000).is_empty());
    }

    #[test]
    fn decoder_handles_split_samples_and_wav_headers() {
        let mut d = Decoder::new();
        let bytes = s16(&[1000, -1000, 2000]);
        let mut out = d.push(&bytes[..1]).unwrap();
        out.extend(d.push(&bytes[1..3]).unwrap());
        out.extend(d.push(&bytes[3..]).unwrap());
        out.extend(d.finish().unwrap());
        assert_eq!(out.len(), 3);
        assert!((out[2] - 2000.0 / 32768.0).abs() < 1e-6);
        // A 24 kHz WAV streams through with its header dropped, split anywhere.
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&[1, 0, 1, 0]);
        wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
        wav.extend_from_slice(&[2, 0, 16, 0]);
        wav.extend_from_slice(b"data\xff\xff\xff\xff");
        wav.extend_from_slice(&s16(&[500; 10]));
        let mut d = Decoder::new();
        let mut out = Vec::new();
        for c in wav.chunks(7) {
            out.extend(d.push(c).unwrap());
        }
        out.extend(d.finish().unwrap());
        assert_eq!(out.len(), 10);
        assert!(Decoder::new().push(b"RIFF\0\0\0\0WAVX").is_err());
    }

    #[test]
    fn host_base_and_key_state_without_a_name() {
        assert_eq!(host("https://api.groq.com/openai/v1"), "api.groq.com");
        assert_eq!(host("http://localhost:8080/v1"), "localhost:8080");
        let c = CloudSpeech {
            api_key_secret: " ".into(),
            ..CloudSpeech::default()
        };
        assert_eq!(
            c.endpoint("audio/speech"),
            "https://api.openai.com/v1/audio/speech"
        );
        assert_eq!(c.host(), "api.openai.com");
        assert_eq!(key_state(&c), KeyState::NotNeeded);
        assert!(api_key(&c).unwrap().is_none());
        // `provider` defaults, and config written before providers existed still reads.
        let old: CloudSpeech =
            serde_json::from_str(r#"{"base_url":"http://localhost:8080/v1"}"#).unwrap();
        assert_eq!(old.provider, Provider::Openai);
        assert_eq!(old.host(), "localhost:8080");
    }

    #[test]
    fn another_provider_reads_the_openai_defaults_as_its_own() {
        let c = CloudSpeech {
            provider: Provider::Elevenlabs,
            ..CloudSpeech::default()
        };
        // The OpenAI key is never sent to another host.
        assert_eq!(c.key_name(), "elevenlabs.api_key");
        assert_eq!(c.stt_model_or("scribe_v1"), "scribe_v1");
        assert_eq!(c.tts_model_or("eleven_flash_v2_5"), "eleven_flash_v2_5");
        assert_eq!(c.tts_voice_or("v"), "v");
        assert_eq!(c.host(), "api.elevenlabs.io");
        let set = CloudSpeech {
            provider: Provider::Cartesia,
            tts_model: " sonic-3 ".into(),
            tts_voice: String::new(),
            api_key_secret: "work.cartesia".into(),
            ..CloudSpeech::default()
        };
        assert_eq!(set.tts_model_or("sonic-2"), "sonic-3");
        assert_eq!(set.tts_voice_or("v"), "v");
        assert_eq!(set.key_name(), "work.cartesia");
        assert_eq!(CloudSpeech::default().key_name(), "openai.api_key");
        for p in [
            Provider::Openai,
            Provider::Elevenlabs,
            Provider::Fish,
            Provider::Deepgram,
            Provider::Cartesia,
        ] {
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
        }
    }
}
