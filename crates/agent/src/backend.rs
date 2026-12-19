//! One seam for "which client streams this model" (12 §6, 05 §2.5).
//!
//! Cursor's AgentService is Connect-RPC/protobuf over HTTP/2 and not
//! OpenAI-shaped, so genai has no adapter for it; `crates/cursor` is that
//! adapter and this module is the only place in `agent` that reaches it.
//!
//! Named provider targets are final: their streams use a reused genai client
//! without auth/login resolvers; only built-in ids use the shared resolver.

use std::collections::HashSet;
use std::pin::Pin;
use std::sync::LazyLock;

use cursor::chat_stream;
use futures::{Stream, StreamExt};
use genai::Headers;
use genai::adapter::AdapterKind;
use genai::chat::{
    ChatFrameSink, ChatMessage, ChatOptions, ChatRequest, ChatRole, ChatStreamEvent,
    CompletionTokensDetails, FrameCtx, PromptTokensDetails, RawFrameRef, ReasoningEffort,
    StopReason, StreamEnd, Usage, UsageCost, UsageCostSource,
};
use genai::resolver::{AuthData, Endpoint};
use genai::{Client, ModelIden, ModelSpec, ServiceTarget};
use models::{Protocol, Resolved};
use parking_lot::RwLock;
use runtime::SessionId;

use crate::OpenRouterConfig;
use crate::frame::Transport;
use crate::loop_::ns;
use crate::providers::Gateway;
use crate::supervisor::Auth;

/// Zen's one base URL (85 §0.2); the protocol picks the path under it.
pub(crate) const ZEN_ENDPOINT: &str = "https://opencode.ai/zen/v1/";
/// OpenCode Go's base: the API family is in the path ([`go_endpoint`]); the
/// public model list is `{GO_BASE}v1/models`.
pub(crate) const GO_BASE: &str = "https://opencode.ai/inference/go/";

/// Appended when a user gateway answers Zen's `ModelProtocolUnsupported` (85 §0.8).
const BUILTIN_HINT: &str =
    "built-in provider — set the `opencode` / `opencode-go` / `openrouter` secret instead";

/// One model call's events, from genai or the Cursor backend.
pub(crate) type EventStream = Pin<Box<dyn Stream<Item = Result<ChatStreamEvent, String>> + Send>>;

/// 47 §3.3: the private stop classification beside the raw provider string.
/// A recognised normal completion (`end_turn`, `stop`, `STOP`, …; genai
/// normalises the provider forms, Cursor emits `end_turn` itself) with no tool
/// calls is a natural yield. A missing or unknown reason, truncation, filtering
/// or a stop sequence is not: those never authorise a same-turn continuation.
pub(crate) fn natural_stop(end: &StreamEnd) -> bool {
    matches!(end.captured_stop_reason, Some(StopReason::Completed(_)))
        && end.captured_tool_calls().is_none_or(|c| c.is_empty())
}

/// Which client streams a model. Chosen when the model is set
/// ([`Backend::for_model`]), never per call.
#[derive(Clone)]
pub(crate) enum Backend {
    /// A genai adapter, a protocol target theuth builds itself (Zen, 85 §0.2),
    /// or a named OpenAI-compatible gateway (05 §3) — the last two looked up
    /// in `auth` per call so `/provider add` and a new key are live.
    Genai { client: Client, auth: Auth },
    /// Cursor's AgentService (05 §2.5); the bearer is `login`'s token (the `cursor`
    /// login, or a Cursor account instance's).
    Cursor {
        oauth: oauth::Store,
        login: oauth::Provider,
        pause_all: Option<runtime::PauseAllGate>,
    },
}

/// 85 §2: a genai `ServiceTarget` theuth chooses instead of letting genai
/// infer it from the id — the kind decides the wire format and the URL path.
#[derive(Clone, Debug)]
pub(crate) struct ProtocolTarget {
    pub kind: AdapterKind,
    pub endpoint: Endpoint,
    pub auth: AuthData,
    /// An account instance logged in to this login kind: `auth` is filled per call
    /// from the instance's grant ([`oauth_target`]).
    pub login: Option<&'static oauth::Provider>,
}

/// The OpenAI API, where an OpenAI account's key goes.
const OPENAI_API: &str = "https://api.openai.com/v1/";
/// The Anthropic API (keys and Claude subscriptions alike).
const ANTHROPIC_API: &str = "https://api.anthropic.com/v1/";
/// The xAI API (keys and SuperGrok logins alike).
const XAI_API: &str = "https://api.x.ai/v1/";
/// A ChatGPT subscription's Responses backend (design doc 05 §2.3).
pub(crate) const CODEX_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/";

/// Models that answered Chat Completions with a 400 instructing us to use
/// `/v1/responses` — remembered for the process lifetime so every later call
/// (and [`Backend::transport`]) routes straight to [`AdapterKind::OpenAIResp`].
static RESPONSES_MODELS: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// Models that rejected `reasoning_effort = "none"` with a 400 — remembered
/// for the process lifetime so `"off"` omits `reasoning_effort` on later calls.
static NO_NONE_EFFORT_MODELS: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

pub(crate) fn responses_remembered(resolved: &Resolved) -> bool {
    RESPONSES_MODELS.read().contains(&resolved.id)
}

fn remember_responses_model(resolved: &Resolved) {
    RESPONSES_MODELS.write().insert(resolved.id.clone());
}

fn no_none_effort_remembered(resolved: &Resolved) -> bool {
    NO_NONE_EFFORT_MODELS.read().contains(&resolved.id)
}

fn remember_no_none_effort(resolved: &Resolved) {
    NO_NONE_EFFORT_MODELS.write().insert(resolved.id.clone());
}

/// Whether `url` is OpenAI's first-party developer API host (`api.openai.com`).
pub(crate) fn openai_api_host(url: &str) -> bool {
    url_host(url).is_some_and(|h| h == "api.openai.com")
}

/// Whether a first-party OpenAI (`api.openai.com`) model should route to
/// [`AdapterKind::OpenAIResp`] (`/v1/responses`) rather than Chat Completions.
///
/// True for:
/// - any model remembered after a 400 `"use /v1/responses"` fallback,
/// - every catalog model with `reasoning: true` (o-series, GPT-5+, GPT-6+, Astra, Sol, ...),
/// - any unlisted slug genai's [`AdapterKind::from_model`] routes to `OpenAIResp`
///   (`gpt-5*`, `gpt-6*`, `*-codex`, `*-pro`), or o1/o3/o4 / `astra` slugs.
pub(crate) fn openai_prefers_responses(resolved: &Resolved) -> bool {
    if responses_remembered(resolved) {
        return true;
    }
    if resolved.model.as_ref().is_some_and(|m| m.reasoning) {
        return true;
    }
    let s = slug(resolved);
    if matches!(AdapterKind::from_model(s), Ok(AdapterKind::OpenAIResp)) {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.contains("astra")
}

/// Whether a provider error indicates the model requires `/v1/responses`
/// instead of `/v1/chat/completions` (e.g. OpenAI 400 `"Function tools with
/// reasoning_effort are not supported for ... in /v1/chat/completions. To use
/// function tools, use /v1/responses ..."` or `"only supported in v1/responses"`).
pub(crate) fn needs_responses_api_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("use /v1/responses")
        || lower.contains("only supported in v1/responses")
        || lower.contains("only supported in /v1/responses")
        || (lower.contains("/v1/chat/completions") && lower.contains("/v1/responses"))
}

/// Whether a provider error indicates the model rejected `reasoning_effort = 'none'`.
pub(crate) fn unsupported_none_effort_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("does not support 'none'")
        || lower.contains("does not support \"none\"")
        || lower.contains("'none' is not supported")
        || lower.contains("\"none\" is not supported")
        || ((lower.contains("reasoning_effort")
            || lower.contains("reasoning.effort")
            || lower.contains("supported values are"))
            && (lower.contains("'none'") || lower.contains("\"none\""))
            && (lower.contains("unsupported")
                || lower.contains("invalid")
                || lower.contains("not support")))
}

/// Normalize `effort` for the wire adapter `kind`.
///
/// Only OpenAI-wire adapters ([`AdapterKind::OpenAI`] and
/// [`AdapterKind::OpenAIResp`]) serialize [`ReasoningEffort::Zero`] as
/// `"none"`, which reasoning-only models (`gpt-6.3-astra`, `gpt-5`, `o3`, …)
/// reject with HTTP 400. For those adapters, map `Zero` ("off") to:
/// - `None` (omit the parameter) if the model already rejected `'none'` at
///   runtime in this process,
/// - `Some(ReasoningEffort::Zero)` if the catalog lists `"none"`,
/// - the lowest listed effort keyword (`minimal`, then `low`) when the catalog
///   does not list `"none"`,
/// - `None` when the catalog lists only higher values (e.g. `medium`/`high`) or
///   no effort keywords at all,
/// - `Some(ReasoningEffort::Zero)` for unlisted models (`model: None`), leaving
///   the 400 fallback in [`Backend::stream_with_context`] to retry with `None`
///   and remember the model if `'none'` is rejected.
pub(crate) fn resolve_effort_for_wire(
    resolved: &Resolved,
    kind: AdapterKind,
    effort: Option<ReasoningEffort>,
) -> Option<ReasoningEffort> {
    if !matches!(effort, Some(ReasoningEffort::Zero)) {
        return effort;
    }
    if !matches!(kind, AdapterKind::OpenAI | AdapterKind::OpenAIResp) {
        return effort;
    }
    if no_none_effort_remembered(resolved) {
        return None;
    }
    let Some(model) = resolved.model.as_ref() else {
        return effort;
    };
    let values: Vec<&str> = model
        .reasoning_options
        .iter()
        .filter_map(|o| match o {
            models::ReasoningOption::Effort { values } => Some(values.iter().map(String::as_str)),
            _ => None,
        })
        .flatten()
        .collect();
    if values.is_empty() {
        return None;
    }
    if values.iter().any(|v| v.eq_ignore_ascii_case("none")) {
        return Some(ReasoningEffort::Zero);
    }
    [
        ("minimal", ReasoningEffort::Minimal),
        ("low", ReasoningEffort::Low),
    ]
    .into_iter()
    .find(|(name, _)| values.iter().any(|v| v.eq_ignore_ascii_case(name)))
    .map(|(_, e)| e)
}

/// Convert a Chat Completions [`ChatRequest`] (top-level `system`, no inline
/// system message) into the Responses shape [`crate::frame::Frame`] builds for
/// [`Transport::OpenAiResp`]: system prompt as `messages[0]` and empty
/// top-level `instructions` (which enables GPT-6.2+ prompt caching and keeps
/// Codex compatible).
fn reshape_for_responses(req: &mut ChatRequest) {
    if let Some(sys) = req.system.take()
        && !sys.is_empty()
    {
        if !req
            .messages
            .first()
            .is_some_and(|m| m.role == ChatRole::System)
        {
            req.messages.insert(0, ChatMessage::system(sys));
        }
        req.system = Some(String::new());
    }
}

/// The target for a Zen model (`opencode/*` with a key: kind from the catalog
/// protocol, else the prefix guess), a Go model (`opencode-go/*` with a key,
/// [`go_target`]), an account instance ([`account_target`]) or a user gateway
/// ([`gateway_kind`]); `None` lets genai resolve the id itself.
pub(crate) fn target_for(resolved: &Resolved, auth: &Auth) -> Option<ProtocolTarget> {
    let provider = resolved.provider.as_deref()?;
    let mut target = if provider == "opencode-go" {
        auth.opencode_go_key().map(|k| go_target(resolved, k))
    } else if let Some(kind) = auth.instance(provider) {
        account_target(resolved, kind, auth.key(provider), auth.login(provider))
    } else {
        let zen = (provider == "opencode")
            .then(|| auth.opencode_key())
            .flatten();
        protocol_target(resolved, zen, auth.gateway(provider))
    }?;
    if target.kind == AdapterKind::OpenAI && responses_remembered(resolved) {
        target.kind = AdapterKind::OpenAIResp;
    }
    Some(target)
}

/// An account instance's target (`anthropic-work`): its key on the kind's API (a key
/// beats a login, as for the kind itself), else its login's shape with `login` set so
/// [`genai_request`] fills the auth per call, else the kind's API with no auth
/// ([`genai_request`] refuses it). Never `None` (genai would infer the kind's own
/// account) except for a Cursor account, which has its own backend.
fn account_target(
    resolved: &Resolved,
    kind: &'static oauth::Provider,
    key: Option<String>,
    logged_in: bool,
) -> Option<ProtocolTarget> {
    let family = &*kind.ns;
    if family == "cursor" {
        return None;
    }
    if let Some(key) = key.filter(|k| !k.is_empty()) {
        let (adapter, endpoint) = match family {
            "anthropic" => (AdapterKind::Anthropic, ANTHROPIC_API),
            "xai" => (AdapterKind::Xai, XAI_API),
            _ => (openai_kind(resolved), OPENAI_API),
        };
        return Some(ProtocolTarget {
            kind: adapter,
            endpoint: Endpoint::from_static(endpoint),
            auth: AuthData::Key(key),
            login: None,
        });
    }
    let (adapter, endpoint) = match family {
        "anthropic" => (AdapterKind::Anthropic, ANTHROPIC_API),
        "xai" => (AdapterKind::Xai, XAI_API),
        _ => (AdapterKind::OpenAIResp, CODEX_ENDPOINT),
    };
    Some(ProtocolTarget {
        kind: adapter,
        endpoint: Endpoint::from_static(endpoint),
        auth: AuthData::None,
        login: logged_in.then_some(kind),
    })
}

/// The adapter an OpenAI key speaks for `resolved`: Responses for every
/// reasoning / GPT-5+ / GPT-6+ / o-series / Astra / remembered model or a
/// catalog protocol asking for Responses, else chat completions.
fn openai_kind(resolved: &Resolved) -> AdapterKind {
    if openai_prefers_responses(resolved) {
        return AdapterKind::OpenAIResp;
    }
    resolved
        .model
        .as_ref()
        .and_then(|m| m.protocol)
        .map_or(AdapterKind::OpenAI, kind_of)
}

/// The target a subscription login speaks (design doc 05 §2.3), its token from `p`'s grant
/// (refreshed when due): OpenAI → the ChatGPT Codex backend, Anthropic → the Messages API
/// with the Claude Code bearer and betas, xAI → the token as the key. Shared by the kinds'
/// own logins (`supervisor::client`'s resolver) and their account instances.
pub(crate) async fn oauth_target(
    family: &str,
    p: &oauth::Provider,
    store: &oauth::Store,
) -> Result<ProtocolTarget, String> {
    let t = store.access(p).await?;
    let (kind, endpoint, auth) = match family {
        "openai" => (
            AdapterKind::OpenAIResp,
            CODEX_ENDPOINT,
            AuthData::RequestOverride {
                url: format!("{CODEX_ENDPOINT}responses"),
                headers: Headers::from(vec![
                    ("Authorization", format!("Bearer {}", t.access_token)),
                    ("chatgpt-account-id", t.account_id.unwrap_or_default()),
                    ("OpenAI-Beta", "responses=v1".to_owned()),
                    ("originator", "codex_cli_rs".to_owned()),
                ]),
            },
        ),
        "anthropic" => {
            let cc = crate::claude_code::global().current();
            (
                AdapterKind::Anthropic,
                ANTHROPIC_API,
                AuthData::RequestOverride {
                    url: format!("{ANTHROPIC_API}messages?beta=true"),
                    headers: Headers::from(vec![
                        ("Authorization", format!("Bearer {}", t.access_token)),
                        ("anthropic-version", "2023-06-01".to_owned()),
                        ("User-Agent", cc.user_agent()),
                        ("anthropic-beta", cc.betas),
                        ("x-app", "cli".to_owned()),
                        (
                            "anthropic-dangerous-direct-browser-access",
                            "true".to_owned(),
                        ),
                    ]),
                },
            )
        }
        "xai" => (AdapterKind::Xai, XAI_API, AuthData::Key(t.access_token)),
        other => return Err(format!("{other}: no model API for its login")),
    };
    Ok(ProtocolTarget {
        kind,
        endpoint: Endpoint::from_static(endpoint),
        auth,
        login: None,
    })
}

/// [`target_for`] with its key sources resolved (testable without a vault).
fn protocol_target(
    resolved: &Resolved,
    zen_key: Option<String>,
    gateway: Option<Gateway>,
) -> Option<ProtocolTarget> {
    // `Resolved.model` is a sibling for an unknown id (protocol stripped); the
    // guess must read the real slug, not the sibling's.
    let protocol = resolved.model.as_ref().and_then(|m| m.protocol);
    if let Some(key) = zen_key {
        return Some(ProtocolTarget {
            kind: kind_of(protocol.unwrap_or_else(|| Protocol::guess(slug(resolved)))),
            endpoint: Endpoint::from_static(ZEN_ENDPOINT),
            auth: AuthData::Key(key),
            login: None,
        });
    }
    let gw = gateway?;
    let kind = gateway_kind(protocol, &gw);
    // 177 E4: a keyless local provider's calls still go through genai, whose
    // OpenAI adapter needs a key: a placeholder servers that check none ignore.
    let key = if gw.key.is_empty() {
        KEYLESS_PLACEHOLDER.to_owned()
    } else {
        gw.key
    };
    let endpoint = if kind == AdapterKind::Gemini {
        gemini_base(&gw.base_url)
    } else {
        gw.base_url
    };
    Some(ProtocolTarget {
        kind,
        endpoint: Endpoint::from_owned(endpoint),
        auth: AuthData::Key(key),
        login: None,
    })
}

/// A gateway's adapter: its model's `models.json` protocol, else its
/// `providers.yaml` row's, else Gemini on Google's Gemini API host (its
/// OpenAI-compatible surface rejects OpenAI's cache fields, and the native
/// one reports implicit-cache hits), else OpenAI chat completions.
fn gateway_kind(model: Option<Protocol>, gw: &Gateway) -> AdapterKind {
    model
        .map(kind_of)
        .or_else(|| gw.protocol.map(|p| p.kind()))
        .unwrap_or_else(|| {
            if gemini_api_host(&gw.base_url) {
                AdapterKind::Gemini
            } else {
                AdapterKind::OpenAI
            }
        })
}

/// Google's Gemini API host (`generativelanguage.googleapis.com`), whose
/// models are the built-in `google/*` ones.
pub(crate) const GEMINI_API_HOST: &str = "generativelanguage.googleapis.com";

fn url_host(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()?
        .host_str()
        .map(str::to_ascii_lowercase)
}

/// `url` is on [`GEMINI_API_HOST`].
pub(crate) fn gemini_api_host(url: &str) -> bool {
    url_host(url).is_some_and(|h| h == GEMINI_API_HOST)
}

/// `url` is on a Google API host (`*.googleapis.com`: the Gemini API, Vertex
/// `aiplatform`), whose OpenAI-compatible endpoints reject OpenAI's
/// `prompt_cache_key` / `prompt_cache_retention` with a 400.
pub(crate) fn google_api_host(url: &str) -> bool {
    url_host(url).is_some_and(|h| h == "googleapis.com" || h.ends_with(".googleapis.com"))
}

/// A Gemini-protocol base: genai appends `models/<id>:…`, so the
/// OpenAI-compatible suffix (`…/v1beta/openai/`) goes (`…/v1beta/`).
fn gemini_base(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let base = trimmed.strip_suffix("/openai").unwrap_or(trimmed);
    format!("{base}/")
}

/// A Go model's target: its catalog protocol's family, else chat completions —
/// Go serves every text model on every family (it translates), so an unknown
/// id needs no guess.
fn go_target(resolved: &Resolved, key: String) -> ProtocolTarget {
    let kind = resolved
        .model
        .as_ref()
        .and_then(|m| m.protocol)
        .map_or(AdapterKind::OpenAI, kind_of);
    ProtocolTarget {
        kind,
        endpoint: Endpoint::from_static(go_endpoint(kind)),
        auth: AuthData::Key(key),
        login: None,
    }
}

/// Go's base per API family (Console docs, harnesses § Base URLs); genai
/// appends `chat/completions`, `responses`, `messages` or `models/<id>:…`.
fn go_endpoint(kind: AdapterKind) -> &'static str {
    match kind {
        AdapterKind::Anthropic => "https://opencode.ai/inference/go/anthropic/v1/",
        AdapterKind::Gemini => "https://opencode.ai/inference/go/google/v1beta/",
        _ => "https://opencode.ai/inference/go/openai/v1/",
    }
}

/// 177 E4: the Bearer value a keyless local provider's model calls carry.
pub(crate) const KEYLESS_PLACEHOLDER: &str = "local";

/// 85 §0.2: protocol → the genai adapter that speaks it.
fn kind_of(p: Protocol) -> AdapterKind {
    match p {
        Protocol::Anthropic => AdapterKind::Anthropic,
        Protocol::OpenaiResponses => AdapterKind::OpenAIResp,
        Protocol::Gemini => AdapterKind::Gemini,
        Protocol::OpenaiChat => AdapterKind::OpenAI,
    }
}

/// 85 §0.6: everything theuth adds to an OpenRouter request, in one place —
/// `provider` preferences and the trailing `cache_control` breakpoint for
/// Anthropic-backed models as body fields, header overrides as headers. genai
/// merges `extra_body` into the chat payload and `extra_headers` into the
/// request; the fork's dedicated OpenRouter options are a rename of these.
fn openrouter_options(
    resolved: &Resolved,
    cfg: &OpenRouterConfig,
    opts: ChatOptions,
) -> ChatOptions {
    if ns(&resolved.genai) != "open_router" {
        return opts;
    }
    let mut body = serde_json::Map::new();
    if let Some(p) = &cfg.provider {
        body.insert("provider".into(), p.clone());
    }
    if resolved
        .model
        .as_ref()
        .and_then(|m| m.canonical.as_deref())
        .is_some_and(|c| c.starts_with("anthropic/"))
    {
        body.insert(
            "cache_control".into(),
            serde_json::json!({"type": "ephemeral"}),
        );
    }
    let headers: Vec<(String, String)> = [
        ("HTTP-Referer", &cfg.referer),
        ("X-OpenRouter-Title", &cfg.title),
    ]
    .into_iter()
    .filter_map(|(k, v)| v.as_ref().map(|v| (k.to_owned(), v.clone())))
    .collect();
    let opts = if body.is_empty() {
        opts
    } else {
        opts.with_extra_body(serde_json::Value::Object(body))
    };
    if headers.is_empty() {
        opts
    } else {
        opts.with_extra_headers(Headers::from(headers))
    }
}

/// 177 E2: the body field that switches a local server's chat template out
/// of thinking (vLLM, llama.cpp, omlx, SGLang read it), merged last. Never
/// paired with an effort keyword: genai's omlx adapter turns any
/// `reasoning_effort` into `enable_thinking: true`.
pub(crate) fn thinking_off(opts: ChatOptions) -> ChatOptions {
    opts.with_extra_body(serde_json::json!({
        "chat_template_kwargs": {"enable_thinking": false}
    }))
}

/// OpenCode Go's client rules: theuth's own user agent, the theuth session id
/// as `x-opencode-session` (a request without it is a 400 `MissingSessionID`),
/// and the key as a Bearer on every API family (genai's Anthropic and Gemini
/// adapters send only their own key header). Merged over headers already set.
fn go_headers(session: SessionId, key: &str, opts: ChatOptions) -> ChatOptions {
    let mut headers = opts.extra_headers.clone().unwrap_or_default();
    headers.merge(vec![
        ("Authorization", format!("Bearer {key}")),
        ("User-Agent", format!("theuth/{}", platform::version::get())),
        ("x-opencode-session", session.to_string()),
    ]);
    opts.with_extra_headers(headers)
}

/// Go reports what a call charged in `usage.cost` (`usageMetadata.cost` on
/// Gemini) on its final usage frame — 0 within the plan's limits; genai reads
/// it on the OpenAI families only. Forwards every frame to the limits tap and
/// keeps the last amount for [`GoCost::fill`].
struct GoCost {
    tap: std::sync::Arc<crate::limits::HeaderTap>,
    usd: parking_lot::Mutex<Option<f64>>,
}

impl GoCost {
    /// The reported charge as the call's provider-reported cost, unless genai already read one.
    fn fill(&self, end: &mut StreamEnd) {
        let Some(amount) = *self.usd.lock() else {
            return;
        };
        let usage = end.captured_usage.get_or_insert_default();
        if usage.cost.is_none() {
            usage.cost = Some(UsageCost {
                amount,
                currency: "USD".into(),
                source: UsageCostSource::ProviderReported,
            });
        }
    }
}

/// `usage.cost` / `usageMetadata.cost` of one frame's JSON, when it has one.
fn go_frame_cost(data: &str) -> Option<f64> {
    if !data.contains("\"cost\"") {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(data).ok()?;
    let usage = v.get("usage").or_else(|| v.get("usageMetadata"))?;
    usage
        .get("cost")?
        .as_f64()
        .filter(|c| c.is_finite() && *c >= 0.0)
}

impl ChatFrameSink for GoCost {
    fn on_frame(&self, ctx: &FrameCtx, frame: RawFrameRef<'_>) {
        self.tap.on_frame(ctx, frame);
        if let Some(c) = go_frame_cost(frame.data) {
            *self.usd.lock() = Some(c);
        }
    }

    fn on_end(&self, ctx: &FrameCtx, end: &StreamEnd) {
        self.tap.on_end(ctx, end);
    }

    fn on_error(&self, ctx: &FrameCtx, err: &genai::Error) {
        self.tap.on_error(ctx, err);
    }

    fn on_response(
        &self,
        ctx: &FrameCtx,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) {
        self.tap.on_response(ctx, status, headers);
    }
}

/// Adapters whose streaming path speaks OpenAI Chat Completions SSE
/// (`OpenAIAdapter::util_to_web_request_data` + `OpenAIStreamer`).
fn is_openai_chat_adapter(kind: AdapterKind) -> bool {
    !matches!(
        kind,
        AdapterKind::Anthropic
            | AdapterKind::MiniMax
            | AdapterKind::OpenAIResp
            | AdapterKind::Gemini
            | AdapterKind::GeminiIx
            | AdapterKind::Vertex
            | AdapterKind::BedrockApi
            | AdapterKind::BedrockSigv4
            | AdapterKind::Ollama
            | AdapterKind::OllamaCloud
            | AdapterKind::Cohere
    )
}

fn usage_has_tokens(u: &Usage) -> bool {
    u.prompt_tokens.is_some()
        || u.completion_tokens.is_some()
        || u.total_tokens.is_some()
        || u.prompt_tokens_details.is_some()
        || u.completion_tokens_details.is_some()
}

fn usage_has_positive_tokens(u: &Usage) -> bool {
    u.prompt_tokens.is_some_and(|n| n > 0)
        || u.completion_tokens.is_some_and(|n| n > 0)
        || u.total_tokens.is_some_and(|n| n > 0)
}

fn nonneg_i32(v: Option<&serde_json::Value>) -> Option<i32> {
    let v = v?;
    let n = v
        .as_i64()
        .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))?;
    i32::try_from(n).ok().filter(|&n| n >= 0)
}

fn pos_i32(v: Option<&serde_json::Value>) -> Option<i32> {
    nonneg_i32(v).filter(|&n| n > 0)
}

fn parse_usage_cost(v: Option<&serde_json::Value>) -> Option<UsageCost> {
    let amount = match v? {
        serde_json::Value::Number(n) => n.as_f64()?,
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    (amount.is_finite() && amount >= 0.0).then(|| UsageCost {
        amount,
        currency: "USD".into(),
        source: UsageCostSource::ProviderReported,
    })
}

/// Extract an OpenAI-compatible `usage` object from one SSE frame's JSON payload.
/// Tolerates unknown or non-standard sub-fields and reads `prompt_tokens`,
/// `completion_tokens`, `total_tokens`, `prompt_tokens_details` (`cached_tokens`,
/// `cache_creation_tokens` / `cache_write_tokens`), `completion_tokens_details`,
/// and `cost`. Returns `None` when the frame carries no token counts.
fn openai_frame_usage(data: &str) -> Option<Usage> {
    if !data.contains("\"usage\"") {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(data).ok()?;
    let u = v
        .get("usage")
        .or_else(|| v.pointer("/x_groq/usage"))?
        .as_object()?;
    let prompt_tokens_details = u
        .get("prompt_tokens_details")
        .and_then(serde_json::Value::as_object)
        .map(|d| PromptTokensDetails {
            cache_creation_tokens: pos_i32(
                d.get("cache_creation_tokens")
                    .or_else(|| d.get("cache_write_tokens")),
            ),
            cache_creation_details: None,
            cached_tokens: pos_i32(d.get("cached_tokens")),
            audio_tokens: pos_i32(d.get("audio_tokens")),
        });
    let completion_tokens_details = u
        .get("completion_tokens_details")
        .and_then(serde_json::Value::as_object)
        .map(|d| CompletionTokensDetails {
            accepted_prediction_tokens: pos_i32(d.get("accepted_prediction_tokens")),
            rejected_prediction_tokens: pos_i32(d.get("rejected_prediction_tokens")),
            reasoning_tokens: pos_i32(d.get("reasoning_tokens")),
            audio_tokens: pos_i32(d.get("audio_tokens")),
        });
    let mut usage = Usage {
        prompt_tokens: nonneg_i32(u.get("prompt_tokens")),
        prompt_tokens_details,
        completion_tokens: nonneg_i32(u.get("completion_tokens")),
        completion_tokens_details,
        total_tokens: nonneg_i32(u.get("total_tokens")),
        cost: parse_usage_cost(u.get("cost")),
    };
    usage.compact_details();
    usage_has_tokens(&usage).then_some(usage)
}

/// Fallback usage extractor for OpenAI-compatible SSE streams.
///
/// `genai`'s `OpenAIStreamer` captures `usage` only on chunks with a non-null
/// `finish_reason` or an empty `choices` array before `[DONE]`. Proxies and
/// gateways (LiteLLM, vLLM, etc.) can also attach `usage` to a content chunk
/// with `finish_reason: null`, a trailing chunk with a dummy empty choice, or
/// a frame after `[DONE]`. This sink forwards every frame to `inner` and
/// records the last frame's token usage so [`Self::fill`] populates
/// `StreamEnd::captured_usage` whenever `genai` left it empty (or all-zero).
struct OpenAiUsageTap {
    inner: std::sync::Arc<dyn ChatFrameSink>,
    usage: parking_lot::Mutex<Option<Usage>>,
}

impl OpenAiUsageTap {
    fn fill(&self, end: &mut StreamEnd) {
        let Some(mut fallback) = self.usage.lock().clone() else {
            return;
        };
        let keep_existing = end.captured_usage.as_ref().is_some_and(|existing| {
            usage_has_positive_tokens(existing)
                || (usage_has_tokens(existing) && !usage_has_positive_tokens(&fallback))
        });
        if keep_existing {
            return;
        }
        if fallback.cost.is_none() {
            fallback.cost = end.captured_usage.as_ref().and_then(|u| u.cost.clone());
        }
        end.captured_usage = Some(fallback);
    }
}

impl ChatFrameSink for OpenAiUsageTap {
    fn on_frame(&self, ctx: &FrameCtx, frame: RawFrameRef<'_>) {
        self.inner.on_frame(ctx, frame);
        if let Some(mut next) = openai_frame_usage(frame.data) {
            let mut slot = self.usage.lock();
            if slot.as_ref().is_some_and(usage_has_positive_tokens)
                && !usage_has_positive_tokens(&next)
            {
                return;
            }
            if next.cost.is_none() {
                next.cost = slot.as_ref().and_then(|prev| prev.cost.clone());
            }
            *slot = Some(next);
        }
    }

    fn on_end(&self, ctx: &FrameCtx, end: &StreamEnd) {
        self.inner.on_end(ctx, end);
    }

    fn on_error(&self, ctx: &FrameCtx, err: &genai::Error) {
        self.inner.on_error(ctx, err);
    }

    fn on_response(
        &self,
        ctx: &FrameCtx,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) {
        self.inner.on_response(ctx, status, headers);
    }
}

impl Backend {
    /// The `cursor` namespace (the `cursor` login, or a Cursor account instance's, whose
    /// ids the catalog routes there) is the one id genai cannot serve; everything else,
    /// gateways included, goes through the genai client.
    pub(crate) fn for_model(resolved: &Resolved, client: &Client, auth: &Auth) -> Backend {
        if ns(&resolved.genai) == "cursor" {
            let login = match resolved.provider.as_deref() {
                Some(p) if auth.instance(p).is_some() => oauth::instance(&oauth::CURSOR, p),
                _ => oauth::CURSOR,
            };
            Backend::Cursor {
                oauth: auth.oauth.clone(),
                login,
                pause_all: auth.pause_all.clone(),
            }
        } else {
            Backend::Genai {
                client: client.clone(),
                auth: auth.clone(),
            }
        }
    }

    /// 177 E2: `resolved` is served by a local model server over the OpenAI
    /// chat protocol — a custom provider (gateway) of kind OpenAI with a
    /// runtime preset or a loopback host (R2-5, not a LAN gateway in front of
    /// cloud models), or genai's own omlx adapter — where `chat_template_kwargs`
    /// steers thinking.
    pub(crate) fn local_openai(&self, resolved: &Resolved) -> bool {
        let Backend::Genai { auth, .. } = self else {
            return false;
        };
        match target_for(resolved, auth) {
            Some(t) => {
                t.kind == AdapterKind::OpenAI
                    && resolved
                        .provider
                        .as_deref()
                        .and_then(|p| auth.gateway(p))
                        .is_some_and(|g| g.on_this_machine())
            }
            None => ns(&resolved.genai) == "omlx",
        }
    }

    /// Cache marks for `resolved` (07 §3): Cursor places none; a protocol
    /// target or gateway by the kind theuth chose (Zen Claude → Anthropic
    /// breakpoints, Zen GPT → `prompt_cache_key`); genai adapters by resolved
    /// kind. Both by endpoint too: a Google host takes no cache fields.
    pub(crate) async fn transport(&self, resolved: &Resolved) -> Result<Transport, String> {
        match self {
            Backend::Cursor { .. } => Ok(Transport::Plain),
            Backend::Genai { client, auth } => match target_for(resolved, auth) {
                Some(t) => Ok(Transport::of(t.kind, t.endpoint.base_url())),
                None => {
                    let target = resolve_genai_target(client, resolved).await?;
                    Ok(Transport::of(
                        target.model.adapter_kind,
                        target.endpoint.base_url(),
                    ))
                }
            },
        }
    }

    /// 01a25c7c-8688: whether `resolved` goes out on an Anthropic subscription
    /// (Claude Code OAuth login) rather than an API-key / gateway route. Reuses
    /// the exact routing rule of [`genai_request`].
    #[cfg(test)]
    pub(crate) fn is_anthropic_subscription(&self, resolved: &Resolved) -> bool {
        let Backend::Genai { auth, .. } = self else {
            return false;
        };
        is_anthropic_subscription_route(resolved, auth)
    }

    /// Non-streaming one-shot call (`exec_chat`, `stream: false`) through the
    /// same auth, `claude_code::wire`, `pause_all`, and preflight choke point as
    /// [`Self::stream_with_context`]. Used by Anthropic prompt-cache keep-warm
    /// pings (where Anthropic requires `stream: false` for `max_tokens: 0`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn chat_once_with_context(
        &self,
        resolved: &Resolved,
        req: ChatRequest,
        opts: &ChatOptions,
        session: SessionId,
        owner_turn_session: Option<SessionId>,
    ) -> Result<genai::chat::ChatResponse, String> {
        let gate = match self {
            Backend::Genai { auth, .. } => auth.pause_all.as_ref(),
            Backend::Cursor { pause_all, .. } => pause_all.as_ref(),
        };
        if let Some(gate) = gate
            && gate.is_paused()
            && !owner_turn_session.is_some_and(|s| gate.is_owner_driven(s))
        {
            return Err(runtime::PAUSED_ERROR.to_owned());
        }
        let reply = opts
            .max_tokens
            .or_else(|| resolved.model.as_ref().map(|m| m.limit.output))
            .map_or(0, u64::from);
        crate::tokens::preflight(resolved, &req, reply)?;
        let (bytes, flat) = crate::tokens::request_size(&req);
        let id = resolved.id.clone();
        match self {
            Backend::Cursor { .. } => Err("keep-warm is not supported on Cursor backend".into()),
            Backend::Genai { client, auth } => {
                let GenaiCall {
                    client,
                    mut target,
                    mut kind,
                    label,
                    limit_auth: _,
                    subscription,
                    ..
                } = genai_request(client, resolved, auth).await?;
                let mut req = req;
                crate::frame::sanitize_for_wire(&mut req, kind, Some(&label));
                if crate::wire_images::needs_fit(&mut req, kind) {
                    req = tokio::task::spawn_blocking(move || {
                        crate::wire_images::fit_request(&mut req, kind);
                        req
                    })
                    .await
                    .map_err(|e| format!("image downscale failed: {e}"))?;
                }
                let (mut req, _names) = if subscription {
                    let (req, names) = crate::claude_code::global().current().wire.outgoing(req);
                    (req, Some(names))
                } else {
                    (req, None)
                };
                if kind == AdapterKind::OpenAIResp {
                    reshape_for_responses(&mut req);
                }
                let go_key = (resolved.provider.as_deref() == Some("opencode-go"))
                    .then(|| auth.opencode_go_key())
                    .flatten();
                let opts = if opts.capture_usage.is_none() {
                    opts.clone().with_capture_usage(true)
                } else {
                    opts.clone()
                };
                let opts = thought_connection(reply_cap(opts, resolved), &label);
                let opts = openrouter_options(resolved, &auth.openrouter, opts);
                let mut opts = match &go_key {
                    Some(k) => go_headers(session, k, opts),
                    None => opts,
                };
                opts.reasoning_effort =
                    resolve_effort_for_wire(resolved, kind, opts.reasoning_effort);
                let mut retried_responses = false;
                let mut retried_none = false;
                let resp = loop {
                    let can_retry = (!retried_responses && kind == AdapterKind::OpenAI)
                        || (!retried_none
                            && matches!(kind, AdapterKind::OpenAI | AdapterKind::OpenAIResp)
                            && matches!(opts.reasoning_effort, Some(ReasoningEffort::Zero)));
                    let attempt_req = if can_retry {
                        req.clone()
                    } else {
                        std::mem::take(&mut req)
                    };
                    match client
                        .exec_chat(target.clone(), attempt_req, Some(&opts))
                        .await
                    {
                        Ok(resp) => break resp,
                        Err(e) => {
                            let err = provider_error(e);
                            if !retried_responses
                                && kind == AdapterKind::OpenAI
                                && needs_responses_api_error(&err)
                            {
                                tracing::info!(
                                    model = %resolved.id,
                                    "chat completions rejected with /v1/responses hint; retrying on Responses API"
                                );
                                remember_responses_model(resolved);
                                kind = AdapterKind::OpenAIResp;
                                target.model = ModelIden::new(
                                    AdapterKind::OpenAIResp,
                                    target_model(resolved, AdapterKind::OpenAIResp).to_owned(),
                                );
                                reshape_for_responses(&mut req);
                                opts.reasoning_effort =
                                    resolve_effort_for_wire(resolved, kind, opts.reasoning_effort);
                                retried_responses = true;
                                continue;
                            }
                            if !retried_none
                                && matches!(kind, AdapterKind::OpenAI | AdapterKind::OpenAIResp)
                                && matches!(opts.reasoning_effort, Some(ReasoningEffort::Zero))
                                && unsupported_none_effort_error(&err)
                            {
                                tracing::info!(
                                    model = %resolved.id,
                                    "model rejected reasoning_effort 'none'; retrying with effort omitted"
                                );
                                remember_no_none_effort(resolved);
                                opts.reasoning_effort = None;
                                retried_none = true;
                                continue;
                            }
                            if let Some(n) = crate::compact::overflow_numbers(&err) {
                                crate::tokens::learn(
                                    &resolved.id,
                                    bytes,
                                    flat,
                                    u64::from(n.prompt),
                                );
                            }
                            return Err(err);
                        }
                    }
                };
                if let Some(p) = resp.usage.prompt_tokens {
                    crate::tokens::learn(&id, bytes, flat, u64::try_from(p).unwrap_or(0));
                }
                Ok(resp)
            }
        }
    }

    /// Open the stream for one model call (default: ALWAYS refused while `pause_all` is ON;
    /// used by background side calls, titles, suggestions, consolidation, etc.).
    /// 137G G1: the one choke point — a request over the model's ceiling is
    /// refused here, locally ([`crate::tokens::preflight`]); every reported
    /// usage (and a provider's overflow count) teaches the model's bytes/token.
    #[cfg(test)]
    pub(crate) fn stream<'a>(
        &'a self,
        resolved: &'a Resolved,
        req: ChatRequest,
        opts: &'a ChatOptions,
        session: SessionId,
    ) -> impl std::future::Future<Output = Result<EventStream, String>> + 'a {
        self.stream_with_owner(resolved, req, opts, session, None)
    }

    /// Open the stream for a turn/owner-blocking call on `turn_session`: passes while
    /// `pause_all` is ON if and only if `turn_session` belongs to an owner-driven tree.
    pub(crate) fn stream_for_turn<'a>(
        &'a self,
        resolved: &'a Resolved,
        req: ChatRequest,
        opts: &'a ChatOptions,
        conversation: SessionId,
        turn_session: SessionId,
    ) -> impl std::future::Future<Output = Result<EventStream, String>> + 'a {
        self.stream_with_owner(resolved, req, opts, conversation, Some(turn_session))
    }

    /// Single choke-point implementation for [`Self::stream`] and [`Self::stream_for_turn`],
    /// avoiding duplicated `if/else` async state machines on the stack.
    pub(crate) async fn stream_with_owner(
        &self,
        resolved: &Resolved,
        req: ChatRequest,
        opts: &ChatOptions,
        session: SessionId,
        owner_turn_session: Option<SessionId>,
    ) -> Result<EventStream, String> {
        self.stream_with_context(
            resolved,
            req,
            opts,
            session,
            owner_turn_session,
            crate::limits::LimitsHub::global().clone(),
            crate::clock::system_clock(),
        )
        .await
    }

    /// Like [`Self::stream_with_owner`], recording response headers into `limits`
    /// using `clock` so callers with an injectable clock observe matching timestamps.
    ///
    /// A boxed future, not an `async fn`: an `async fn` body (and everything it awaits) is compiled
    /// again in every crate that polls it; through this box other crates share one compiled copy.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stream_with_context<'a>(
        &'a self,
        resolved: &'a Resolved,
        req: ChatRequest,
        opts: &'a ChatOptions,
        session: SessionId,
        owner_turn_session: Option<SessionId>,
        limits: crate::limits::LimitsHub,
        clock: std::sync::Arc<dyn crate::clock::ParkClock>,
    ) -> futures::future::BoxFuture<'a, Result<EventStream, String>> {
        Box::pin(async move {
            let gate = match self {
                Backend::Genai { auth, .. } => auth.pause_all.as_ref(),
                Backend::Cursor { pause_all, .. } => pause_all.as_ref(),
            };
            if let Some(gate) = gate
                && gate.is_paused()
                && !owner_turn_session.is_some_and(|s| gate.is_owner_driven(s))
            {
                return Err(runtime::PAUSED_ERROR.to_owned());
            }
            let reply = opts
                .max_tokens
                .or_else(|| resolved.model.as_ref().map(|m| m.limit.output))
                .map_or(0, u64::from);
            crate::tokens::preflight(resolved, &req, reply)?;
            // R2-4: images/PDFs count flat, not per byte — the learner sees text only.
            let (bytes, flat) = crate::tokens::request_size(&req);
            let id = resolved.id.clone();
            match self {
                Backend::Cursor {
                    oauth: store,
                    login,
                    pause_all: _,
                } => {
                    let t = store.access(login).await?;
                    // 194: the request's explicit effort (no default is set for
                    // Cursor, `frame::default_effort`) replaces the slug's reasoning.
                    let effort = opts.reasoning_effort.as_ref();
                    chat_stream(
                        &t.access_token,
                        slug(resolved),
                        effort,
                        req,
                        &session.to_string(),
                    )
                    .await
                }
                Backend::Genai { client, auth } => {
                    let GenaiCall {
                        client,
                        mut target,
                        mut kind,
                        label,
                        limit_auth,
                        subscription,
                        ..
                    } = genai_request(client, resolved, auth).await?;
                    let mut req = req;
                    crate::frame::sanitize_for_wire(&mut req, kind, Some(&label));
                    // Images over this provider's limit are downscaled in this copy of the
                    // request; the history and the stored attachment stay as they were.
                    if crate::wire_images::needs_fit(&mut req, kind) {
                        req = tokio::task::spawn_blocking(move || {
                            crate::wire_images::fit_request(&mut req, kind);
                            req
                        })
                        .await
                        .map_err(|e| format!("image downscale failed: {e}"))?;
                    }
                    // An Anthropic subscription call is shaped as Claude Code's
                    // (`claude_code::wire`); the reply gets theuth's tool names back.
                    let (mut req, names) = if subscription {
                        let (req, names) =
                            crate::claude_code::global().current().wire.outgoing(req);
                        (req, Some(names))
                    } else {
                        (req, None)
                    };
                    if kind == AdapterKind::OpenAIResp {
                        reshape_for_responses(&mut req);
                    }
                    let tap = crate::limits::HeaderTap::with_hub_and_clock(
                        &label,
                        limit_auth,
                        slug(resolved),
                        limits,
                        clock,
                    );
                    // Go with a key: its headers, and its reported charge read off the frames.
                    let go_key = (resolved.provider.as_deref() == Some("opencode-go"))
                        .then(|| auth.opencode_go_key())
                        .flatten();
                    let (base_sink, go_cost): (std::sync::Arc<dyn ChatFrameSink>, _) = match go_key
                    {
                        Some(_) => {
                            let c = std::sync::Arc::new(GoCost {
                                tap,
                                usd: parking_lot::Mutex::new(None),
                            });
                            (c.clone(), Some(c))
                        }
                        None => (tap, None),
                    };
                    // Default usage capture on for every streaming call unless the caller explicitly
                    // disabled it (`Some(false)`), so OpenAI-compatible adapters always send
                    // `stream_options: {"include_usage": true}` and parse the trailing usage chunk.
                    let opts = if opts.capture_usage.is_none() {
                        opts.clone().with_capture_usage(true)
                    } else {
                        opts.clone()
                    };
                    let capture_usage = opts.capture_usage != Some(false);
                    let opts = thought_connection(reply_cap(opts, resolved), &label);
                    let opts = openrouter_options(resolved, &auth.openrouter, opts);
                    let mut opts = match &go_key {
                        Some(k) => go_headers(session, k, opts),
                        None => opts,
                    };
                    opts.reasoning_effort =
                        resolve_effort_for_wire(resolved, kind, opts.reasoning_effort);
                    let mut retried_responses = false;
                    let mut retried_none = false;
                    let (buffered, stream, openai_usage) = loop {
                        let (attempt_sink, openai_usage) =
                            if capture_usage && is_openai_chat_adapter(kind) {
                                let u = std::sync::Arc::new(OpenAiUsageTap {
                                    inner: base_sink.clone(),
                                    usage: parking_lot::Mutex::new(None),
                                });
                                (u.clone() as std::sync::Arc<dyn ChatFrameSink>, Some(u))
                            } else {
                                (base_sink.clone(), None)
                            };
                        let attempt_opts = opts.clone().with_raw_frame_sink_arc(attempt_sink);
                        let can_retry = (!retried_responses && kind == AdapterKind::OpenAI)
                            || (!retried_none
                                && matches!(kind, AdapterKind::OpenAI | AdapterKind::OpenAIResp)
                                && matches!(opts.reasoning_effort, Some(ReasoningEffort::Zero)));
                        let attempt_req = if can_retry {
                            req.clone()
                        } else {
                            std::mem::take(&mut req)
                        };
                        let mut resp = match client
                            .exec_chat_stream(target.clone(), attempt_req, Some(&attempt_opts))
                            .await
                        {
                            Ok(r) => r,
                            Err(e) => {
                                let err = provider_error(e);
                                if !retried_responses
                                    && kind == AdapterKind::OpenAI
                                    && needs_responses_api_error(&err)
                                {
                                    tracing::info!(
                                        model = %resolved.id,
                                        "chat completions rejected with /v1/responses hint; retrying on Responses API"
                                    );
                                    remember_responses_model(resolved);
                                    kind = AdapterKind::OpenAIResp;
                                    target.model = ModelIden::new(
                                        AdapterKind::OpenAIResp,
                                        target_model(resolved, AdapterKind::OpenAIResp).to_owned(),
                                    );
                                    reshape_for_responses(&mut req);
                                    opts.reasoning_effort = resolve_effort_for_wire(
                                        resolved,
                                        kind,
                                        opts.reasoning_effort,
                                    );
                                    retried_responses = true;
                                    continue;
                                }
                                if !retried_none
                                    && matches!(kind, AdapterKind::OpenAI | AdapterKind::OpenAIResp)
                                    && matches!(opts.reasoning_effort, Some(ReasoningEffort::Zero))
                                    && unsupported_none_effort_error(&err)
                                {
                                    tracing::info!(
                                        model = %resolved.id,
                                        "model rejected reasoning_effort 'none'; retrying with effort omitted"
                                    );
                                    remember_no_none_effort(resolved);
                                    opts.reasoning_effort = None;
                                    retried_none = true;
                                    continue;
                                }
                                if let Some(n) = crate::compact::overflow_numbers(&err) {
                                    crate::tokens::learn(
                                        &resolved.id,
                                        bytes,
                                        flat,
                                        u64::from(n.prompt),
                                    );
                                }
                                return Err(err);
                            }
                        };
                        if !can_retry {
                            break (Vec::new(), resp.stream, openai_usage);
                        }
                        // `EventSourceStream` emits a synthetic `ChatStreamEvent::Start` before
                        // polling the underlying HTTP stream, so HTTP 400 errors arrive right
                        // after `Start`. Drain past `Start` while a fallback retry is possible.
                        let mut buffered: Vec<Result<ChatStreamEvent, String>> = Vec::new();
                        let first_err = loop {
                            match resp.stream.next().await {
                                Some(Ok(ev @ ChatStreamEvent::Start)) => buffered.push(Ok(ev)),
                                Some(Ok(ev)) => {
                                    buffered.push(Ok(ev));
                                    break None;
                                }
                                Some(Err(e)) => break Some(provider_error(e)),
                                None => break None,
                            }
                        };
                        if let Some(err) = first_err {
                            if !retried_responses
                                && kind == AdapterKind::OpenAI
                                && needs_responses_api_error(&err)
                            {
                                tracing::info!(
                                    model = %resolved.id,
                                    "chat completions stream rejected with /v1/responses hint; retrying on Responses API"
                                );
                                remember_responses_model(resolved);
                                kind = AdapterKind::OpenAIResp;
                                target.model = ModelIden::new(
                                    AdapterKind::OpenAIResp,
                                    target_model(resolved, AdapterKind::OpenAIResp).to_owned(),
                                );
                                reshape_for_responses(&mut req);
                                opts.reasoning_effort =
                                    resolve_effort_for_wire(resolved, kind, opts.reasoning_effort);
                                retried_responses = true;
                                continue;
                            }
                            if !retried_none
                                && matches!(kind, AdapterKind::OpenAI | AdapterKind::OpenAIResp)
                                && matches!(opts.reasoning_effort, Some(ReasoningEffort::Zero))
                                && unsupported_none_effort_error(&err)
                            {
                                tracing::info!(
                                    model = %resolved.id,
                                    "model stream rejected reasoning_effort 'none'; retrying with effort omitted"
                                );
                                remember_no_none_effort(resolved);
                                opts.reasoning_effort = None;
                                retried_none = true;
                                continue;
                            }
                            if let Some(n) = crate::compact::overflow_numbers(&err) {
                                crate::tokens::learn(
                                    &resolved.id,
                                    bytes,
                                    flat,
                                    u64::from(n.prompt),
                                );
                            }
                            buffered.push(Err(err));
                        }
                        break (buffered, resp.stream, openai_usage);
                    };
                    let mapped = stream.map(move |ev| ev.map_err(provider_error));
                    let full: EventStream = if buffered.is_empty() {
                        Box::pin(mapped)
                    } else {
                        Box::pin(futures::stream::iter(buffered).chain(mapped))
                    };
                    Ok(Box::pin(full.map(move |mut ev| {
                        if let (Ok(e), Some(n)) = (&mut ev, &names) {
                            *e = n.event(std::mem::replace(e, ChatStreamEvent::Start));
                        }
                        if let (Ok(ChatStreamEvent::End(end)), Some(u)) = (&mut ev, &openai_usage) {
                            u.fill(end);
                        }
                        if let (Ok(ChatStreamEvent::End(end)), Some(c)) = (&mut ev, &go_cost) {
                            c.fill(end);
                        }
                        if let Ok(ChatStreamEvent::End(end)) = &ev
                            && let Some(p) =
                                end.captured_usage.as_ref().and_then(|u| u.prompt_tokens)
                        {
                            crate::tokens::learn(&id, bytes, flat, u64::try_from(p).unwrap_or(0));
                        }
                        ev
                    })))
                }
            }
        })
    }
}

/// Resolved genai dispatch parameters for [`Backend::stream`].
struct GenaiCall<'a> {
    client: &'a Client,
    #[cfg_attr(not(test), allow(dead_code))]
    spec: ModelSpec,
    target: ServiceTarget,
    kind: AdapterKind,
    label: String,
    limit_auth: &'static str,
    subscription: bool,
}

/// 01a25c7c-8688: whether `resolved` goes out on an Anthropic subscription
/// (Claude Code OAuth login) rather than an API-key / gateway route. Shares
/// the exact routing rule of [`genai_request`].
pub(crate) fn is_anthropic_subscription_route(resolved: &Resolved, auth: &Auth) -> bool {
    match target_for(resolved, auth) {
        Some(t) => {
            let account = resolved
                .provider
                .as_deref()
                .filter(|p| auth.instance(p).is_some());
            account.is_some() && t.kind == AdapterKind::Anthropic && t.login.is_some()
        }
        None => ns(&resolved.genai) == "anthropic" && auth.login("anthropic"),
    }
}

/// 01a25c7c-8688: effective keep-warm ping enablement for `resolved` given the
/// `agent.endless.keep_warm_pings` setting (`None` = on for API-key routes,
/// off for subscription routes).
pub(crate) fn keep_warm_enabled_for_model(
    setting: Option<bool>,
    resolved: &Resolved,
    auth: &Auth,
) -> bool {
    setting.unwrap_or_else(|| !is_anthropic_subscription_route(resolved, auth))
}

/// 01a25c7c-8688: machine-level default keep-warm ping enablement for
/// Settings › Memory, reusing [`is_anthropic_subscription_route`].
pub(crate) fn default_keep_warm_for_auth(
    catalog: &models::Catalog,
    configured: &(dyn Fn(&str) -> bool + Send + Sync),
    default_model: Option<&str>,
    auth: &Auth,
) -> bool {
    if let Some(id) = default_model
        && let Ok(resolved) = catalog.resolve(id, configured)
        && (ns(&resolved.genai) == "anthropic"
            || target_for(&resolved, auth).is_some_and(|t| t.kind == AdapterKind::Anthropic))
    {
        return !is_anthropic_subscription_route(&resolved, auth);
    }
    !auth.login("anthropic")
}

/// Resolve a built-in genai model through `client`, upgrading first-party
/// OpenAI (`api.openai.com`) reasoning / GPT-5+ / GPT-6+ / o-series / Astra
/// models (and any model remembered after a 400 `/v1/responses` hint) from
/// Chat Completions (`AdapterKind::OpenAI`) to Responses (`AdapterKind::OpenAIResp`).
/// ChatGPT/Codex OAuth targets are already `OpenAIResp` and stay untouched;
/// third-party OpenAI-compatible gateways stay `OpenAI` unless remembered.
async fn resolve_genai_target(
    client: &Client,
    resolved: &Resolved,
) -> Result<ServiceTarget, String> {
    let mut target = client
        .resolve_service_target(resolved.genai.as_str())
        .await
        .map_err(provider_error)?;
    if target.model.adapter_kind == AdapterKind::OpenAI
        && (responses_remembered(resolved)
            || (openai_api_host(target.endpoint.base_url()) && openai_prefers_responses(resolved)))
    {
        target.model = ModelIden::new(
            AdapterKind::OpenAIResp,
            target_model(resolved, AdapterKind::OpenAIResp).to_owned(),
        );
    }
    Ok(target)
}

/// The client and spec `stream` sends, with the existing limits attribution,
/// and whether the call goes out on an Anthropic subscription — the kind's own
/// (`supervisor::client`'s resolver swaps in its bearer) or an account instance's.
async fn genai_request<'a>(
    client: &'a Client,
    resolved: &Resolved,
    auth: &Auth,
) -> Result<GenaiCall<'a>, String> {
    // 160 §5.4: `limit_auth` names the provider row the response headers feed.
    match target_for(resolved, auth) {
        Some(t) => {
            let account = resolved
                .provider
                .as_deref()
                .filter(|p| auth.instance(p).is_some());
            let logged_in = t.login.is_some();
            let t = match (t.login, account) {
                (Some(kind), Some(name)) => {
                    oauth_target(&kind.ns, &oauth::instance(kind, name), &auth.oauth).await?
                }
                (None, Some(name)) if matches!(t.auth, AuthData::None) => {
                    return Err(format!(
                        "{name} has no API key or login: add a key or log in under Settings › Model providers"
                    ));
                }
                _ => t,
            };
            let label = connection_label(resolved, t.kind);
            let limit_auth = if account.is_some() {
                crate::limits::auth_mode(t.kind, &t.auth, logged_in)
            } else if matches!(label.as_str(), "opencode" | "opencode-go") {
                "api_key"
            } else {
                "gateway"
            };
            let subscription = account.is_some()
                && t.kind == AdapterKind::Anthropic
                && matches!(t.auth, AuthData::RequestOverride { .. });
            let target = ServiceTarget {
                endpoint: t.endpoint,
                auth: t.auth,
                model: ModelIden::new(t.kind, target_model(resolved, t.kind).to_owned()),
            };
            Ok(GenaiCall {
                client: crate::supervisor::protocol_client()?,
                spec: target.clone().into(),
                target,
                kind: t.kind,
                label,
                limit_auth,
                subscription,
            })
        }
        None => {
            let target = resolve_genai_target(client, resolved).await?;
            let kind = target.model.adapter_kind;
            Ok(GenaiCall {
                client,
                spec: target.clone().into(),
                limit_auth: crate::limits::auth_mode(kind, &target.auth, auth.login("xai")),
                target,
                kind,
                label: connection_label(resolved, kind),
                subscription: kind == AdapterKind::Anthropic && auth.login("anthropic"),
            })
        }
    }
}

/// The catalog's output limit is the request's `max_tokens` unless the frame
/// already set one (116: the reply budget, clamped to the remaining window);
/// genai's per-adapter guesses are wrong for new ids (Bedrock falls back to 4096).
fn reply_cap(opts: ChatOptions, resolved: &Resolved) -> ChatOptions {
    match &resolved.model {
        // 177 E1: 0 = unknown; a server rejects `max_tokens: 0` (omlx: 422).
        Some(m) if opts.max_tokens.is_none() && m.limit.output > 0 => {
            opts.with_max_tokens(m.limit.output)
        }
        _ => opts,
    }
}

/// 90 §1.4: the name of the account/gateway a request goes to, so a thought
/// signature replays only to its issuer — the theuth provider id
/// (`anthropic`, `openai`, `opencode`, `openrouter`, `amazon-bedrock`, a user
/// gateway's name …), else the adapter kind's lower-case name for an id
/// without a provider.
pub(crate) fn connection_label(resolved: &Resolved, kind: AdapterKind) -> String {
    resolved
        .provider
        .clone()
        .unwrap_or_else(|| kind.as_lower_str().to_owned())
}

/// 90 §1.4: tag the call with its connection, so the signatures it captures
/// replay only to the same connection (genai `ThoughtSignature::readable_by`).
fn thought_connection(opts: ChatOptions, label: &str) -> ChatOptions {
    opts.with_thought_connection(label)
}

/// genai currently wraps AWS credential failures as unsupported features.
/// Keep the provider detail, but explain the failed authentication and recovery.
/// A Zen `ModelProtocolUnsupported` body means the model was reached through a
/// user gateway that speaks only chat completions (85 §0.8): point at the built-in.
/// A Claude Code too-old refusal raises the live client version
/// ([`crate::claude_code`]); the loop resends a turn's call, others say to resend.
fn provider_error(error: genai::Error) -> String {
    match error {
        genai::Error::AdapterNotSupported {
            adapter_kind: AdapterKind::BedrockSigv4,
            feature,
        } if feature.starts_with("AWS credential") => format!(
            "AWS authentication failed: {feature}\nCheck the selected AWS profile and credentials. \
             If it uses SSO, run `aws sso login --profile <profile>` (or `aws sso login` for the default profile), then retry."
        ),
        error => {
            let text = error.to_string();
            if text.contains("ModelProtocolUnsupported") {
                format!("{text}\n{BUILTIN_HINT}")
            } else if let Some(v) = crate::claude_code::global().heal(&text) {
                format!("{text}\ntheuth updated its Claude Code client version to {v}; resend.")
            } else {
                text
            }
        }
    }
}

/// The models a Cursor account may use (`ListModels`; 05 §2.5): Cursor is not
/// in models.dev, so the backend is asked.
pub(crate) async fn cursor_models(token: &str) -> Result<Vec<cursor::Model>, String> {
    cursor::models(token).await
}

/// Whether `resolved` can receive image parts through the backend that
/// would stream it (52 §3): the catalog says the model accepts images
/// **and** the backend is genai. Cursor's AgentService serialises text parts
/// only, so a Cursor id is text-only whatever its catalog sibling supports.
/// This is the one capability rule for `ModelInfo.image`, the loop's routing
/// branch, and vision-fallback validation.
pub(crate) fn supports_images(resolved: &Resolved) -> bool {
    ns(&resolved.genai) != "cursor" && resolved.model.as_ref().is_some_and(|m| m.image)
}

/// The model id without its `provider/` prefix.
fn slug(resolved: &Resolved) -> &str {
    resolved
        .id
        .split_once('/')
        .map_or(resolved.id.as_str(), |(_, m)| m)
}

/// The model name a protocol target sends: the slug, without the `models/`
/// prefix Google's OpenAI-compatible listing gives its ids
/// (`gemini/models/gemini-2.5-pro`) when genai's Gemini adapter, which
/// inserts `models/` itself, speaks it.
fn target_model(resolved: &Resolved, kind: AdapterKind) -> &str {
    let s = slug(resolved);
    match kind {
        AdapterKind::Gemini => s.strip_prefix("models/").unwrap_or(s),
        _ => s,
    }
}

#[cfg(test)]
mod tests {
    use genai::resolver::ServiceTargetResolver;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn catalog() -> models::Catalog {
        models::Catalog::load(std::path::Path::new("/nonexistent"))
    }

    async fn oauth_auth() -> (crate::TestDir, Auth) {
        let scratch = crate::test_dir("backend-oauth-route");
        let vault = std::sync::Arc::new(
            secrets::Vault::open(scratch.path(), secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let auth = Auth::stub(scratch.path());
        auth.set_vault(Some(vault.clone()));
        for ns in ["openai", "anthropic", "xai"] {
            auth.oauth
                .save(
                    ns,
                    &oauth::Tokens {
                        access_token: format!("{ns}-oauth-token"),
                        refresh_token: None,
                        expires_at: 4_102_444_800,
                        account_id: Some("test-account".into()),
                        plan_type: None,
                    },
                )
                .await
                .unwrap();
            assert!(auth.login(ns), "{ns} login must be in force");
        }
        vault.set("opencode", "zk", None, "test").await.unwrap();
        vault.set("opencode-go", "gk", None, "test").await.unwrap();
        (scratch, auth)
    }

    async fn routed_target(resolved: &Resolved, auth: &Auth) -> ServiceTarget {
        let shared = crate::supervisor::client(auth.clone()).unwrap();
        let GenaiCall {
            client,
            spec,
            label,
            limit_auth,
            subscription,
            ..
        } = genai_request(&shared, resolved, auth).await.unwrap();
        // Every login is in force here: only the built-in Anthropic id is
        // shaped as Claude Code's; a gateway or Zen target never is.
        assert_eq!(
            subscription,
            target_for(resolved, auth).is_none() && ns(&resolved.genai) == "anthropic",
            "{}",
            resolved.id
        );
        if target_for(resolved, auth).is_some() {
            assert_eq!(label, resolved.provider.as_deref().unwrap());
            assert_eq!(
                limit_auth,
                if matches!(label.as_str(), "opencode" | "opencode-go") {
                    "api_key"
                } else {
                    "gateway"
                }
            );
        }
        // Resolves only; no chat, listing, or token refresh can contact a host.
        client.resolve_service_target(spec).await.unwrap()
    }

    /// A `gateway` row at `base` (row `protocol`) serving `model` (its
    /// `models.json` `protocol`): the routed target and the transport.
    async fn gateway_route(
        base: &str,
        row: Option<crate::providers::GatewayProtocol>,
        model: &str,
        protocol: Option<Protocol>,
    ) -> (ServiceTarget, Transport) {
        let (scratch, auth) = oauth_auth().await;
        auth.gateways.write().unwrap().insert(
            "gateway".into(),
            Gateway {
                base_url: base.into(),
                key: "gateway-key".into(),
                runtime: None,
                protocol: row,
            },
        );
        std::fs::write(
            scratch.path().join("models.json"),
            serde_json::json!({"gateway": {"models": {model: {
                "id": model, "name": model, "protocol": protocol,
                "limit": {"context": 0, "output": 0}
            }}}})
            .to_string(),
        )
        .unwrap();
        let resolved = models::Catalog::load(scratch.path())
            .resolve(&format!("gateway/{model}"), &|_| true)
            .unwrap();
        let target = routed_target(&resolved, &auth).await;
        assert!(
            matches!(&target.auth, AuthData::Key(k) if k == "gateway-key"),
            "gateway key replaced: {:?}",
            target.auth
        );
        let backend = Backend::Genai {
            client: Client::new().unwrap(),
            auth,
        };
        let transport = backend.transport(&resolved).await.unwrap();
        (target, transport)
    }

    async fn assert_gateway_route(base: &str, protocol: Option<Protocol>, kind: AdapterKind) {
        let (target, _) = gateway_route(base, None, "x", protocol).await;
        assert_eq!(target.endpoint.base_url(), base, "gateway endpoint changed");
        assert_eq!(target.model.adapter_kind, kind, "gateway kind changed");
        assert_eq!(&*target.model.model_name, "x");
    }

    const GOOGLE_OPENAI: &str = "https://generativelanguage.googleapis.com/v1beta/openai/";

    // A gateway on Google's Gemini API host speaks native Gemini by default:
    // `openai/` dropped from the base, the listing's `models/` prefix dropped
    // from the name (genai inserts it), its own key, no OpenAI cache fields.
    #[tokio::test]
    async fn google_host_gateway_routes_to_native_gemini() {
        let (t, transport) =
            gateway_route(GOOGLE_OPENAI, None, "models/gemini-2.5-flash", None).await;
        assert_eq!(t.model.adapter_kind, AdapterKind::Gemini);
        assert_eq!(
            t.endpoint.base_url(),
            "https://generativelanguage.googleapis.com/v1beta/"
        );
        assert_eq!(&*t.model.model_name, "gemini-2.5-flash");
        assert_eq!(transport, Transport::Plain);
    }

    // `protocol: openai` on a Google host keeps the OpenAI adapter and URL,
    // and the guard drops `prompt_cache_key` / retention (Plain transport).
    #[tokio::test]
    async fn google_host_gateway_explicit_openai_drops_cache_fields() {
        use crate::providers::GatewayProtocol;
        let (t, transport) = gateway_route(
            GOOGLE_OPENAI,
            Some(GatewayProtocol::Openai),
            "models/gemini-2.5-flash",
            None,
        )
        .await;
        assert_eq!(t.model.adapter_kind, AdapterKind::OpenAI);
        assert_eq!(t.endpoint.base_url(), GOOGLE_OPENAI);
        assert_eq!(&*t.model.model_name, "models/gemini-2.5-flash");
        assert_eq!(transport, Transport::Plain);
        // A model's own `models.json` protocol still wins over the row's.
        let (t, _) = gateway_route(
            GOOGLE_OPENAI,
            Some(GatewayProtocol::Openai),
            "x",
            Some(Protocol::Gemini),
        )
        .await;
        assert_eq!(t.model.adapter_kind, AdapterKind::Gemini);
        // Elsewhere an OpenAI gateway keeps its cache key.
        let (_, transport) = gateway_route("https://gateway.example/v1/", None, "x", None).await;
        assert_eq!(transport, Transport::OpenAiLike);
    }

    // `protocol: gemini` on any other host: native Gemini on the wire —
    // `…/v1beta/models/<id>:streamGenerateContent`, the row's key as
    // `x-goog-api-key`, through `Backend::stream`.
    #[tokio::test]
    async fn gemini_protocol_gateway_on_other_host_wire() {
        let server = fake().await;
        let dir = crate::test_dir("backend-gemini-gw");
        let auth = crate::supervisor::Auth::stub(dir.path());
        auth.gateways.write().unwrap().insert(
            "gproxy".into(),
            Gateway {
                base_url: format!("{}/v1beta/openai/", server.uri()),
                key: "gpk".into(),
                runtime: None,
                protocol: Some(crate::providers::GatewayProtocol::Gemini),
            },
        );
        let backend = Backend::Genai {
            client: Client::new().unwrap(),
            auth,
        };
        let resolved = Resolved {
            id: "gproxy/models/gemini-2.5-pro".into(),
            genai: "gproxy::models/gemini-2.5-pro".into(),
            provider: Some("gproxy".into()),
            model: None,
        };
        assert_eq!(
            backend.transport(&resolved).await.unwrap(),
            Transport::Plain
        );
        let req = ChatRequest::new(vec![genai::chat::ChatMessage::user("hi")]);
        let mut s = backend
            .stream(&resolved, req, &ChatOptions::default(), SessionId::new())
            .await
            .unwrap();
        while let Some(ev) = s.next().await {
            if ev.is_err() {
                break;
            }
        }
        let reqs = server.received_requests().await.unwrap();
        let req = reqs.last().unwrap();
        assert_eq!(
            req.url.path(),
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent"
        );
        assert_eq!(
            req.headers
                .get("x-goog-api-key")
                .map(|v| v.to_str().unwrap()),
            Some("gpk")
        );
    }

    #[test]
    fn gemini_base_drops_openai_segment_only() {
        for (raw, want) in [
            (
                GOOGLE_OPENAI,
                "https://generativelanguage.googleapis.com/v1beta/",
            ),
            (
                "https://h.example/v1beta/openai",
                "https://h.example/v1beta/",
            ),
            ("https://h.example/v1beta/", "https://h.example/v1beta/"),
            ("https://h.example/myopenai/", "https://h.example/myopenai/"),
        ] {
            assert_eq!(gemini_base(raw), want, "{raw}");
        }
    }

    #[tokio::test]
    async fn oauth_routing_gateway_chat_is_final() {
        assert_gateway_route("https://gateway.example/v1/", None, AdapterKind::OpenAI).await;
    }

    #[tokio::test]
    async fn oauth_routing_gateway_at_openai_endpoint_is_final() {
        assert_gateway_route("https://api.openai.com/v1/", None, AdapterKind::OpenAI).await;
    }

    #[tokio::test]
    async fn oauth_routing_gateway_responses_is_final() {
        assert_gateway_route(
            "https://gateway.example/v1/",
            Some(Protocol::OpenaiResponses),
            AdapterKind::OpenAIResp,
        )
        .await;
    }

    #[tokio::test]
    async fn oauth_routing_gateway_anthropic_is_final() {
        assert_gateway_route(
            "https://gateway.example/v1/",
            Some(Protocol::Anthropic),
            AdapterKind::Anthropic,
        )
        .await;
    }

    #[tokio::test]
    async fn oauth_routing_zen_responses_is_final() {
        let (_scratch, auth) = oauth_auth().await;
        let resolved = catalog()
            .resolve("opencode/gpt-5.6-sol", &|_| true)
            .unwrap();
        let target = routed_target(&resolved, &auth).await;
        assert_eq!(
            target.endpoint.base_url(),
            ZEN_ENDPOINT,
            "Zen endpoint changed"
        );
        assert_eq!(target.model.adapter_kind, AdapterKind::OpenAIResp);
        assert_eq!(&*target.model.model_name, "gpt-5.6-sol");
        assert!(
            matches!(&target.auth, AuthData::Key(k) if k == "zk"),
            "Zen key replaced: {:?}",
            target.auth
        );
    }

    // Go with the `opencode-go` vault key: Go's base and key, the catalog kind,
    // attributed to the `opencode-go:api_key` limits row; genai's adapter is not used.
    #[tokio::test]
    async fn oauth_routing_go_is_final() {
        let (_scratch, auth) = oauth_auth().await;
        let resolved = catalog()
            .resolve("opencode-go/claude-haiku-5-5", &|_| true)
            .unwrap();
        let target = routed_target(&resolved, &auth).await;
        assert_eq!(
            target.endpoint.base_url(),
            "https://opencode.ai/inference/go/anthropic/v1/"
        );
        assert_eq!(target.model.adapter_kind, AdapterKind::Anthropic);
        assert_eq!(&*target.model.model_name, "claude-haiku-5-5");
        assert!(matches!(&target.auth, AuthData::Key(k) if k == "gk"));
        // The legacy vault name (genai's namespace) still keys it.
        let vault = auth.vault().unwrap();
        vault.delete("opencode-go").await.unwrap();
        vault
            .set("opencode_go", "legacy", None, "test")
            .await
            .unwrap();
        let t = target_for(&resolved, &auth).unwrap();
        assert!(matches!(&t.auth, AuthData::Key(k) if k == "legacy"));
    }

    #[tokio::test]
    async fn oauth_routing_builtin_login_rewrites_remain() {
        let (_scratch, auth) = oauth_auth().await;
        for (id, kind, endpoint, url) in [
            (
                "openai/gpt-5.6-sol",
                AdapterKind::OpenAIResp,
                "https://chatgpt.com/backend-api/codex/",
                "https://chatgpt.com/backend-api/codex/responses",
            ),
            (
                "anthropic/claude-opus-5-5",
                AdapterKind::Anthropic,
                "https://api.anthropic.com/v1/",
                "https://api.anthropic.com/v1/messages?beta=true",
            ),
        ] {
            let resolved = catalog().resolve(id, &|_| true).unwrap();
            assert!(target_for(&resolved, &auth).is_none());
            let target = routed_target(&resolved, &auth).await;
            assert_eq!(target.model.adapter_kind, kind, "{id}");
            assert_eq!(target.endpoint.base_url(), endpoint, "{id}");
            assert!(
                matches!(&target.auth, AuthData::RequestOverride { url: actual, .. } if actual == url),
                "{id}: missing login override: {:?}",
                target.auth
            );
        }
        let resolved = catalog().resolve("xai/grok-9-fast", &|_| true).unwrap();
        let target = routed_target(&resolved, &auth).await;
        assert_eq!(target.model.adapter_kind, AdapterKind::Xai);
        assert!(matches!(&target.auth, AuthData::Key(k) if k == "xai-oauth-token"));
    }

    /// [`oauth_auth`] (every kind's own login in force) plus account instance `name` of
    /// `kind` with `key` as its vault secret, else a login of its own; and a catalog
    /// that knows the instance.
    async fn account_auth(
        kind: &'static oauth::Provider,
        name: &str,
        key: Option<&str>,
    ) -> (crate::TestDir, Auth, models::Catalog) {
        let (scratch, auth) = oauth_auth().await;
        auth.instances.write().unwrap().insert(name.into(), kind);
        match key {
            Some(k) => {
                let vault = auth.vault().unwrap();
                vault.set(name, k, None, "test").await.unwrap();
            }
            None => auth
                .oauth
                .save(
                    name,
                    &oauth::Tokens {
                        access_token: format!("{name}-oauth-token"),
                        refresh_token: None,
                        expires_at: 4_102_444_800,
                        account_id: Some("work-account".into()),
                        plan_type: None,
                    },
                )
                .await
                .unwrap(),
        }
        let catalog = models::Catalog::load_accounts(
            scratch.path(),
            &|_| false,
            &[(name.to_owned(), kind.ns.to_string())],
        );
        (scratch, auth, catalog)
    }

    /// The routed target of account model `id`, with its limits attribution and
    /// whether it is shaped as a Claude subscription call.
    async fn account_route(
        auth: &Auth,
        catalog: &models::Catalog,
        id: &str,
    ) -> (ServiceTarget, String, &'static str, bool) {
        let resolved = catalog.resolve(id, &|_| true).unwrap();
        assert!(
            target_for(&resolved, auth).is_some(),
            "{id} must never reach genai's inference"
        );
        let shared = crate::supervisor::client(auth.clone()).unwrap();
        let GenaiCall {
            client,
            spec,
            label,
            limit_auth,
            subscription,
            ..
        } = genai_request(&shared, &resolved, auth).await.unwrap();
        let target = client.resolve_service_target(spec).await.unwrap();
        (target, label, limit_auth, subscription)
    }

    fn bearer(auth: &AuthData) -> Option<&str> {
        match auth {
            AuthData::RequestOverride { headers, .. } => headers
                .iter()
                .find(|(k, _)| *k == "Authorization")
                .map(|(_, v)| v.as_str()),
            _ => None,
        }
    }

    #[tokio::test]
    async fn account_anthropic_key_routes_to_the_api_with_its_own_key() {
        let (_s, auth, catalog) =
            account_auth(&oauth::ANTHROPIC, "anthropic-work", Some("work-key")).await;
        let (t, label, limit_auth, subscription) =
            account_route(&auth, &catalog, "anthropic-work/claude-opus-5-5").await;
        assert_eq!(t.model.adapter_kind, AdapterKind::Anthropic);
        assert_eq!(t.endpoint.base_url(), ANTHROPIC_API);
        assert_eq!(t.model.model_name.to_string(), "claude-opus-5-5");
        assert!(matches!(&t.auth, AuthData::Key(k) if k == "work-key"));
        assert_eq!(
            (label.as_str(), limit_auth, subscription),
            ("anthropic-work", "api_key", false)
        );
    }

    #[tokio::test]
    async fn account_anthropic_login_is_a_subscription_call_on_its_own_grant() {
        let (_s, auth, catalog) = account_auth(&oauth::ANTHROPIC, "anthropic-work", None).await;
        let (t, label, limit_auth, subscription) =
            account_route(&auth, &catalog, "anthropic-work/claude-opus-5-5").await;
        assert_eq!(t.model.adapter_kind, AdapterKind::Anthropic);
        assert!(matches!(&t.auth, AuthData::RequestOverride { url, .. }
                if url == "https://api.anthropic.com/v1/messages?beta=true"));
        // Its own token, never the kind's (`anthropic-oauth-token`).
        assert_eq!(bearer(&t.auth), Some("Bearer anthropic-work-oauth-token"));
        assert_eq!(
            (label.as_str(), limit_auth, subscription),
            ("anthropic-work", "oauth", true)
        );
    }

    #[tokio::test]
    async fn account_openai_login_routes_to_codex_on_its_own_grant() {
        let (_s, auth, catalog) = account_auth(&oauth::OPENAI, "openai-work", None).await;
        let (t, _, limit_auth, subscription) =
            account_route(&auth, &catalog, "openai-work/gpt-5.6-sol").await;
        assert_eq!(t.model.adapter_kind, AdapterKind::OpenAIResp);
        assert_eq!(t.endpoint.base_url(), CODEX_ENDPOINT);
        assert!(matches!(&t.auth, AuthData::RequestOverride { url, headers }
                if url == "https://chatgpt.com/backend-api/codex/responses"
                    && headers.iter().any(|(k, v)| k == "chatgpt-account-id" && v == "work-account")));
        assert_eq!(bearer(&t.auth), Some("Bearer openai-work-oauth-token"));
        assert_eq!((limit_auth, subscription), ("oauth", false));
    }

    #[tokio::test]
    async fn account_xai_login_sends_its_token_as_the_key() {
        let (_s, auth, catalog) = account_auth(&oauth::XAI, "xai-two", None).await;
        let (t, _, limit_auth, _) = account_route(&auth, &catalog, "xai-two/grok-9-fast").await;
        assert_eq!(t.model.adapter_kind, AdapterKind::Xai);
        assert!(matches!(&t.auth, AuthData::Key(k) if k == "xai-two-oauth-token"));
        assert_eq!(limit_auth, "oauth");
    }

    #[tokio::test]
    async fn account_without_key_or_login_is_refused_not_sent_as_the_kind() {
        let (_s, auth, catalog) = account_auth(&oauth::ANTHROPIC, "anthropic-work", None).await;
        auth.oauth.remove("anthropic-work").await.unwrap();
        let resolved = catalog
            .resolve("anthropic-work/claude-opus-5-5", &|_| true)
            .unwrap();
        let shared = crate::supervisor::client(auth.clone()).unwrap();
        let Err(e) = genai_request(&shared, &resolved, &auth).await else {
            panic!("an account with no credentials must not be sent");
        };
        assert!(e.contains("no API key or login"), "{e}");
    }

    #[tokio::test]
    async fn account_cursor_streams_on_its_own_login() {
        let (_s, auth, catalog) = account_auth(&oauth::CURSOR, "cursor-two", None).await;
        let resolved = catalog.resolve("cursor-two/auto", &|_| true).unwrap();
        let Backend::Cursor { login, .. } =
            Backend::for_model(&resolved, &Client::new().unwrap(), &auth)
        else {
            panic!("a Cursor account streams through the Cursor backend");
        };
        assert_eq!(login.ns, "cursor-two");
        let resolved = catalog.resolve("cursor/auto", &|_| true).unwrap();
        let Backend::Cursor { login, .. } =
            Backend::for_model(&resolved, &Client::new().unwrap(), &auth)
        else {
            panic!("cursor");
        };
        assert_eq!(login.ns, "cursor");
    }

    fn zen(resolved: &Resolved) -> ProtocolTarget {
        protocol_target(resolved, Some("zk".into()), None).unwrap()
    }

    fn go(resolved: &Resolved) -> ProtocolTarget {
        go_target(resolved, "gk".into())
    }

    // Go: the catalog protocol's API family under `inference/go`, else chat
    // completions (Go translates; no slug guess), always the Go key.
    #[test]
    fn go_targets_follow_catalog_protocol_else_chat_completions() {
        let cat = catalog();
        let r = |id: &str| cat.resolve(id, &|_| true).unwrap();
        let openai = "https://opencode.ai/inference/go/openai/v1/";
        for (id, kind, base) in [
            (
                "opencode-go/claude-haiku-5-5",
                AdapterKind::Anthropic,
                "https://opencode.ai/inference/go/anthropic/v1/",
            ),
            ("opencode-go/gpt-6-luna", AdapterKind::OpenAIResp, openai),
            (
                "opencode-go/gemini-4-argon",
                AdapterKind::Gemini,
                "https://opencode.ai/inference/go/google/v1beta/",
            ),
            ("opencode-go/kimi-k3", AdapterKind::OpenAI, openai),
            // genai's own adapter sent this to chat completions; the catalog says messages.
            (
                "opencode-go/qwen4-max",
                AdapterKind::Anthropic,
                "https://opencode.ai/inference/go/anthropic/v1/",
            ),
            // Unknown ids (no catalog protocol): chat completions, whatever the slug.
            ("opencode-go/claude-opus-9", AdapterKind::OpenAI, openai),
            ("opencode-go/gpt-9", AdapterKind::OpenAI, openai),
        ] {
            let t = go(&r(id));
            assert_eq!((t.kind, t.endpoint.base_url()), (kind, base), "{id}");
            assert!(matches!(&t.auth, AuthData::Key(k) if k == "gk"), "{id}");
        }
    }

    // 85 §0.2: the kind follows the catalog protocol; an unknown Zen id is guessed from its slug.
    #[test]
    fn zen_targets_follow_catalog_protocol_then_prefix_guess() {
        let cat = catalog();
        let r = |id: &str| cat.resolve(id, &|_| true).unwrap();
        for (id, kind) in [
            ("opencode/claude-opus-5-5", AdapterKind::Anthropic),
            ("opencode/gpt-5.6-sol", AdapterKind::OpenAIResp),
            ("opencode/gemini-3.5-flash", AdapterKind::Gemini),
            ("opencode/deepseek-v4-pro", AdapterKind::OpenAI),
            ("opencode/qwen3.8-flash", AdapterKind::Anthropic),
            // Unknown ids: the sibling's protocol is stripped, the slug decides.
            ("opencode/claude-opus-9", AdapterKind::Anthropic),
            ("opencode/grok-9-fast", AdapterKind::OpenAIResp),
            ("opencode/gemini-9", AdapterKind::Gemini),
            ("opencode/kimi-k9", AdapterKind::OpenAI),
        ] {
            let t = zen(&r(id));
            assert_eq!(t.kind, kind, "{id}");
            assert_eq!(t.endpoint.base_url(), ZEN_ENDPOINT, "{id}");
            assert!(matches!(&t.auth, AuthData::Key(k) if k == "zk"), "{id}");
        }
        // No key, no gateway: genai resolves the id itself.
        assert!(protocol_target(&r("opencode/claude-opus-5-5"), None, None).is_none());
        assert!(protocol_target(&r("anthropic/claude-opus-5-5"), None, None).is_none());
        // A user gateway stays chat completions unless its entry names a protocol.
        let gw = || {
            Some(Gateway {
                base_url: "https://gw.example/v1/".into(),
                key: "gk".into(),
                runtime: None,
                protocol: None,
            })
        };
        let mut g = r("rwx/claude-opus-5-5");
        let t = protocol_target(&g, None, gw()).unwrap();
        assert_eq!(t.kind, AdapterKind::OpenAI);
        assert_eq!(t.endpoint.base_url(), "https://gw.example/v1/");
        assert!(matches!(&t.auth, AuthData::Key(k) if k == "gk"));
        g.model.as_mut().unwrap().protocol = Some(Protocol::Anthropic);
        assert_eq!(
            protocol_target(&g, None, gw()).unwrap().kind,
            AdapterKind::Anthropic
        );
        // Transport follows the chosen kind, not the provider.
        assert_eq!(
            Transport::of(zen(&r("opencode/claude-opus-5-5")).kind, ZEN_ENDPOINT),
            Transport::Anthropic
        );
        assert_eq!(
            Transport::of(zen(&r("opencode/gpt-5.6-sol")).kind, ZEN_ENDPOINT),
            Transport::OpenAiResp
        );
    }

    // 90 §1.4: the provider id names the connection; a bare id falls back to the kind.
    #[test]
    fn connection_label_is_provider_then_kind() {
        let cat = catalog();
        let r = |id: &str| cat.resolve(id, &|_| true).unwrap();
        let z = r("opencode/claude-opus-5-5");
        assert_eq!(connection_label(&z, zen(&z).kind), "opencode");
        assert_eq!(
            connection_label(&r("anthropic/claude-opus-5-5"), AdapterKind::Anthropic),
            "anthropic"
        );
        let bare = Resolved {
            id: "gpt-9".into(),
            genai: "gpt-9".into(),
            provider: None,
            model: None,
        };
        assert_eq!(
            connection_label(&bare, AdapterKind::OpenAIResp),
            "openai_resp"
        );
    }

    /// A fake Zen that records every request; the body is irrelevant.
    async fn fake() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("", "text/event-stream"))
            .mount(&server)
            .await;
        server
    }

    async fn send(client: &Client, spec: ModelSpec, opts: &ChatOptions) {
        let req = ChatRequest::new(vec![genai::chat::ChatMessage::user("hi")]);
        let r = client
            .exec_chat_stream(spec, req, Some(opts))
            .await
            .unwrap();
        let mut s = r.stream;
        while let Some(ev) = s.next().await {
            if ev.is_err() {
                break;
            }
        }
    }

    // 85 §0.2: the path and auth header on the wire, per Zen protocol.
    #[tokio::test]
    async fn zen_wire_path_and_auth_header_per_protocol() {
        let server = fake().await;
        let base = format!("{}/zen/v1/", server.uri());
        let client = Client::new().unwrap();
        let cat = catalog();
        let cases = [
            (
                "opencode/claude-opus-5-5",
                "/zen/v1/messages",
                "x-api-key",
                "zk",
            ),
            (
                "opencode/gpt-5.6-sol",
                "/zen/v1/responses",
                "authorization",
                "Bearer zk",
            ),
            (
                "opencode/gemini-3.5-flash",
                "/zen/v1/models/gemini-3.5-flash:streamGenerateContent",
                "x-goog-api-key",
                "zk",
            ),
            (
                "opencode/deepseek-v4-pro",
                "/zen/v1/chat/completions",
                "authorization",
                "Bearer zk",
            ),
        ];
        for (id, want_path, header, value) in cases {
            let resolved = cat.resolve(id, &|_| true).unwrap();
            let t = zen(&resolved);
            let spec: ModelSpec = ServiceTarget {
                endpoint: Endpoint::from_owned(base.clone()),
                auth: t.auth,
                model: ModelIden::new(t.kind, slug(&resolved).to_owned()),
            }
            .into();
            send(&client, spec, &ChatOptions::default()).await;
            let reqs = server.received_requests().await.unwrap();
            let req = reqs.last().unwrap();
            assert_eq!(req.url.path(), want_path, "{id}");
            assert_eq!(
                req.headers.get(header).map(|v| v.to_str().unwrap()),
                Some(value),
                "{id}"
            );
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            if t.kind != AdapterKind::Gemini {
                assert_eq!(body["model"], slug(&resolved), "{id}");
            }
        }
    }

    // Go on the wire: each API family's path under `inference/go`, the key as a
    // Bearer on every family (beside Anthropic's and Gemini's own key header),
    // theuth's user agent and the session id; options' own headers kept.
    #[tokio::test]
    async fn go_wire_path_auth_user_agent_and_session_per_family() {
        let server = fake().await;
        let client = Client::new().unwrap();
        let cat = catalog();
        let session = SessionId::new();
        let ua = format!("theuth/{}", platform::version::get());
        for (id, want_path, native) in [
            (
                "opencode-go/claude-haiku-5-5",
                "/inference/go/anthropic/v1/messages",
                Some("x-api-key"),
            ),
            (
                "opencode-go/gpt-6-luna",
                "/inference/go/openai/v1/responses",
                None,
            ),
            (
                "opencode-go/gemini-4-argon",
                "/inference/go/google/v1beta/models/gemini-4-argon:streamGenerateContent",
                Some("x-goog-api-key"),
            ),
            (
                "opencode-go/kimi-k3",
                "/inference/go/openai/v1/chat/completions",
                None,
            ),
        ] {
            let resolved = cat.resolve(id, &|_| true).unwrap();
            let t = go(&resolved);
            let base = t
                .endpoint
                .base_url()
                .replace("https://opencode.ai", &server.uri());
            let spec: ModelSpec = ServiceTarget {
                endpoint: Endpoint::from_owned(base),
                auth: t.auth,
                model: ModelIden::new(t.kind, slug(&resolved).to_owned()),
            }
            .into();
            let opts = ChatOptions::default()
                .with_extra_headers(Headers::from(vec![("x-a", "1".to_owned())]));
            send(&client, spec, &go_headers(session, "gk", opts)).await;
            let reqs = server.received_requests().await.unwrap();
            let req = reqs.last().unwrap();
            let h = |k: &str| req.headers.get(k).map(|v| v.to_str().unwrap().to_owned());
            assert_eq!(req.url.path(), want_path, "{id}");
            assert_eq!(h("authorization").as_deref(), Some("Bearer gk"), "{id}");
            if let Some(native) = native {
                assert_eq!(h(native).as_deref(), Some("gk"), "{id}");
            }
            assert_eq!(h("user-agent").as_deref(), Some(ua.as_str()), "{id}");
            assert_eq!(h("x-opencode-session"), Some(session.to_string()), "{id}");
            assert_eq!(h("x-a").as_deref(), Some("1"), "{id}");
        }
    }

    // Go's `usage.cost` on an Anthropic `message_delta` (genai reads cost there
    // only from Zen's `ping`) becomes the call's provider-reported cost: 0
    // within the plan, not the catalog's list price. A cost genai read wins.
    #[tokio::test]
    async fn go_anthropic_usage_cost_is_the_reported_cost() {
        let sse = [
            r#"{"type":"message_start","message":{"id":"m","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[],"stop_reason":null,"usage":{"input_tokens":10,"output_tokens":1}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2,"cost":0,"opencode":{"billing_source":"go","allowance":0.0012,"list_cost":0.0012}}}"#,
            r#"{"type":"message_stop"}"#,
        ]
        .iter()
        .map(|d| {
            let ty = serde_json::from_str::<serde_json::Value>(d).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned();
            format!("event: {ty}\ndata: {d}\n\n")
        })
        .collect::<String>();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
            .mount(&server)
            .await;
        let sink = std::sync::Arc::new(GoCost {
            tap: crate::limits::HeaderTap::new("opencode-go", "api_key", "claude-haiku-5-5"),
            usd: parking_lot::Mutex::new(None),
        });
        let spec: ModelSpec = ServiceTarget {
            endpoint: Endpoint::from_owned(format!("{}/anthropic/v1/", server.uri())),
            auth: AuthData::Key("gk".into()),
            model: ModelIden::new(AdapterKind::Anthropic, "claude-haiku-5-5".to_owned()),
        }
        .into();
        let opts = ChatOptions::default()
            .with_capture_usage(true)
            .with_raw_frame_sink_arc(sink.clone());
        let req = ChatRequest::new(vec![genai::chat::ChatMessage::user("hi")]);
        let mut s = Client::new()
            .unwrap()
            .exec_chat_stream(spec, req, Some(&opts))
            .await
            .unwrap()
            .stream;
        let mut end = None;
        while let Some(ev) = s.next().await {
            if let ChatStreamEvent::End(e) = ev.unwrap() {
                end = Some(e);
            }
        }
        let mut end = end.expect("an End event");
        assert!(end.captured_usage.as_ref().unwrap().cost.is_none());
        sink.fill(&mut end);
        let cost = end.captured_usage.as_ref().unwrap().cost.clone().unwrap();
        assert_eq!(
            (cost.amount, cost.source),
            (0.0, UsageCostSource::ProviderReported)
        );
        // Gemini's field; a frame without a cost leaves the amount alone.
        assert_eq!(
            go_frame_cost(r#"{"usageMetadata":{"totalTokenCount":3,"cost":0.25}}"#),
            Some(0.25)
        );
        assert_eq!(go_frame_cost(r#"{"usage":{"output_tokens":2}}"#), None);
        *sink.usd.lock() = Some(9.0);
        sink.fill(&mut end);
        assert_eq!(end.captured_usage.unwrap().cost.unwrap().amount, 0.0);
    }

    // 85 §0.6: provider preferences, the Anthropic trailing breakpoint and header
    // overrides reach an OpenRouter chat request; nothing is added elsewhere.
    #[tokio::test]
    async fn openrouter_passthrough_lands_in_body_and_headers() {
        let cat = catalog();
        let claude = cat
            .resolve("openrouter/anthropic/claude-opus-5.5", &|_| true)
            .unwrap();
        let cfg = OpenRouterConfig {
            provider: Some(serde_json::json!({"order": ["anthropic"], "allow_fallbacks": false})),
            referer: Some("https://example.test".into()),
            title: Some("t".into()),
        };
        let opts = openrouter_options(&claude, &cfg, ChatOptions::default());
        assert_eq!(
            opts.extra_body,
            Some(serde_json::json!({
                "provider": {"order": ["anthropic"], "allow_fallbacks": false},
                "cache_control": {"type": "ephemeral"}
            }))
        );
        // Empty config on a non-Anthropic model: untouched.
        let gpt = cat
            .resolve("openrouter/openai/gpt-5.6-sol", &|_| true)
            .unwrap();
        let plain = openrouter_options(&gpt, &OpenRouterConfig::default(), ChatOptions::default());
        assert!(plain.extra_body.is_none() && plain.extra_headers.is_none());
        // Other providers never see the section.
        let direct = cat.resolve("anthropic/claude-opus-5-5", &|_| true).unwrap();
        assert!(
            openrouter_options(&direct, &cfg, ChatOptions::default())
                .extra_body
                .is_none()
        );

        let server = fake().await;
        let base = format!("{}/api/v1/", server.uri());
        let client = Client::builder()
            .with_service_target_resolver(ServiceTargetResolver::from_resolver_fn(
                move |mut t: ServiceTarget| -> genai::resolver::Result<ServiceTarget> {
                    t.endpoint = Endpoint::from_owned(base.clone());
                    t.auth = AuthData::Key("ork".into());
                    Ok(t)
                },
            ))
            .build()
            .unwrap();
        send(&client, claude.genai.as_str().into(), &opts).await;
        let reqs = server.received_requests().await.unwrap();
        let req = reqs.last().unwrap();
        assert_eq!(req.url.path(), "/api/v1/chat/completions");
        let h = |k: &str| req.headers.get(k).map(|v| v.to_str().unwrap().to_owned());
        assert_eq!(h("authorization").as_deref(), Some("Bearer ork"));
        assert_eq!(h("http-referer").as_deref(), Some("https://example.test"));
        assert_eq!(h("x-openrouter-title").as_deref(), Some("t"));
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(body["model"], "anthropic/claude-opus-5.5");
        assert_eq!(
            body["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );
        assert_eq!(body["provider"]["allow_fallbacks"], false);
    }

    // 85 §0.8: a Zen protocol refusal through a gateway names the built-in.
    #[test]
    fn zen_protocol_unsupported_gets_builtin_hint() {
        let text = provider_error(genai::Error::Internal(
            r#"{"type":"error","error":{"type":"ModelProtocolUnsupported","message":"use /messages"}}"#.into(),
        ));
        assert!(text.contains("ModelProtocolUnsupported") && text.ends_with(BUILTIN_HINT));
        assert_eq!(
            provider_error(genai::Error::Internal("boom".into())),
            "Internal error: boom"
        );
    }

    #[test]
    fn aws_credential_failure_is_actionable_and_not_retried() {
        let detail = "AWS credential resolution failed for profile 'work': token has expired";
        let message = provider_error(genai::Error::AdapterNotSupported {
            adapter_kind: AdapterKind::BedrockSigv4,
            feature: detail.into(),
        });
        assert!(message.contains(detail));
        assert!(message.contains("aws sso login"));
        assert_eq!(
            crate::compact::classify(&message),
            crate::compact::Failure::Deterministic
        );
    }

    // 160 §5.4 / review 160-LIM #4: a gateway's 429 reaches the limits hub
    // through `Backend::stream` (the fork's `on_response`), status `limited`.
    #[tokio::test]
    async fn gateway_429_through_stream_marks_the_row_limited() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("x-ratelimit-limit-requests", "100")
                    .insert_header("x-ratelimit-remaining-requests", "0")
                    .insert_header("x-ratelimit-reset-requests", "6m0s")
                    .insert_header("retry-after", "30")
                    .set_body_raw(r#"{"error":{"message":"slow down"}}"#, "application/json"),
            )
            .mount(&server)
            .await;
        let dir = crate::test_dir("backend-429");
        let auth = crate::supervisor::Auth::stub(dir.path());
        auth.gateways.write().unwrap().insert(
            "z160gw".into(),
            Gateway {
                base_url: format!("{}/v1/", server.uri()),
                key: "gk".into(),
                runtime: None,
                protocol: None,
            },
        );
        let backend = Backend::Genai {
            client: Client::new().unwrap(),
            auth,
        };
        let resolved = Resolved {
            id: "z160gw/m-1".into(),
            genai: "z160gw/m-1".into(),
            provider: Some("z160gw".into()),
            model: None,
        };
        let req = ChatRequest::new(vec![genai::chat::ChatMessage::user("hi")]);
        let opened = backend
            .stream(&resolved, req, &ChatOptions::default(), SessionId::new())
            .await;
        if let Ok(mut s) = opened {
            while let Some(ev) = s.next().await {
                if ev.is_err() {
                    break;
                }
            }
        }
        let snap = crate::limits::LimitsHub::global().snapshot();
        let row = snap
            .providers
            .iter()
            .find(|p| p.id == "z160gw:gateway")
            .expect("gateway row");
        assert_eq!(row.status, crate::limits::LimitStatus::Limited, "{row:?}");
        assert_eq!(row.rates[0].remaining, 0, "{row:?}");
    }

    #[test]
    fn cursor_never_supports_images() {
        let eyes = models::Model {
            id: "claude-sonnet-4-5".into(),
            name: "Sonnet".into(),
            limit: models::Limit {
                context: 200_000,
                output: 8_192,
                ..Default::default()
            },
            cost: None,
            reasoning: false,
            tool_call: true,
            image: true,
            reasoning_options: vec![],
            protocol: None,
            canonical: None,
        };
        let mut r = Resolved {
            id: "cursor/claude-sonnet-4-5".into(),
            genai: "cursor::claude-sonnet-4-5".into(),
            provider: Some("cursor".into()),
            model: Some(eyes.clone()),
        };
        assert!(!supports_images(&r));
        r.genai = "anthropic::claude-sonnet-4-5".into();
        assert!(supports_images(&r));
        r.model.as_mut().unwrap().image = false;
        assert!(!supports_images(&r));
        r.model = None;
        assert!(!supports_images(&r));
    }

    // 116: a frame's reply budget is not overwritten; an unset one still gets the catalog limit.
    #[test]
    fn reply_cap_keeps_a_budget_the_frame_set() {
        let r = Resolved {
            id: "anthropic/claude-sonnet-4-5".into(),
            genai: "anthropic::claude-sonnet-4-5".into(),
            provider: Some("anthropic".into()),
            model: Some(models::Model {
                id: "claude-sonnet-4-5".into(),
                name: "Sonnet".into(),
                limit: models::Limit {
                    context: 200_000,
                    output: 8_192,
                    ..Default::default()
                },
                cost: None,
                reasoning: false,
                tool_call: true,
                image: true,
                reasoning_options: vec![],
                protocol: None,
                canonical: None,
            }),
        };
        let set = ChatOptions::default().with_max_tokens(4_000);
        assert_eq!(reply_cap(set, &r).max_tokens, Some(4_000));
        assert_eq!(
            reply_cap(ChatOptions::default(), &r).max_tokens,
            Some(8_192)
        );
        let unknown = Resolved {
            model: None,
            ..r.clone()
        };
        assert_eq!(reply_cap(ChatOptions::default(), &unknown).max_tokens, None);
        // 177 E1: an output limit of 0 is unknown — no `max_tokens` at all.
        let mut zero = r;
        zero.model.as_mut().unwrap().limit.output = 0;
        assert_eq!(reply_cap(ChatOptions::default(), &zero).max_tokens, None);
    }

    type ModelCallUsageRow = (
        Option<i64>,
        Option<i64>,
        Option<i64>,
        String,
        Option<String>,
        Option<i64>,
    );

    async fn run_compat_stream(
        tag: &str,
        sse: &str,
        use_frame: bool,
    ) -> (
        serde_json::Value,
        crate::cost::CostObservation,
        ModelCallUsageRow,
    ) {
        use wiremock::matchers::path;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
            .mount(&server)
            .await;

        let dir = crate::test_dir(tag);
        let auth = crate::supervisor::Auth::stub(dir.path());
        auth.gateways.write().unwrap().insert(
            "compat".into(),
            Gateway {
                base_url: format!("{}/v1/", server.uri()),
                key: "sk-test".into(),
                runtime: None,
                protocol: None,
            },
        );
        let backend = Backend::Genai {
            client: Client::new().unwrap(),
            auth,
        };
        let resolved = Resolved {
            id: "compat/test-model".into(),
            genai: "compat::test-model".into(),
            provider: Some("compat".into()),
            model: Some(models::Model {
                id: "test-model".into(),
                name: "Test Model".into(),
                limit: models::Limit {
                    context: 128_000,
                    output: 4_096,
                    ..Default::default()
                },
                cost: Some(models::Cost {
                    input: 1.0,
                    output: 2.0,
                    cache_read: Some(0.25),
                    cache_write: None,
                    cache_write_1h: None,
                }),
                reasoning: false,
                tool_call: true,
                image: false,
                reasoning_options: vec![],
                protocol: None,
                canonical: None,
            }),
        };
        let session = SessionId::new();
        let (req, opts) = if use_frame {
            let history = [genai::chat::ChatMessage::user("hi")];
            let frame = crate::frame::Frame {
                tools: &[],
                system: "sys",
                head: None,
                history: &history,
                trailer: None,
                vision: false,
                strip_reasoning: false,
                max_tokens: None,
            };
            frame.request(Transport::OpenAiLike, session, None)
        } else {
            (
                ChatRequest::new(vec![genai::chat::ChatMessage::user("hi")]),
                ChatOptions::default(),
            )
        };
        let mut s = backend
            .stream(&resolved, req, &opts, session)
            .await
            .unwrap();
        let mut end = None;
        while let Some(ev) = s.next().await {
            if let ChatStreamEvent::End(e) = ev.unwrap() {
                end = Some(e);
            }
        }
        let end = end.expect("stream End event");
        let reqs = server.received_requests().await.unwrap();
        let req = reqs.last().expect("one POST /v1/chat/completions");
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();

        let obs = crate::endless::compactor::observation(end.captured_usage.as_ref(), &resolved);
        let store = crate::store::Store::open(&dir.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        store.ensure_owner(session, None).await.unwrap();
        let call = store
            .reserve_call(
                session,
                "req-1",
                0,
                None,
                crate::cost::CallKind::Round,
                resolved.provider.as_deref(),
                Some(&resolved.id),
            )
            .await
            .unwrap();
        store.mark_dispatched(&call).await.unwrap();
        store
            .settle_call(&call, crate::cost::CallStatus::Settled, obs.clone())
            .await
            .unwrap();
        let row: ModelCallUsageRow = sqlx::query_as(
            "SELECT input_tokens, output_tokens, cache_read_tokens, coverage, unknown_reason, estimated_nanos \
             FROM model_calls WHERE call_id = ?",
        )
        .bind(&call.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        (body, obs, row)
    }

    #[tokio::test]
    async fn openai_compat_stream_usage_chunk_records_tokens() {
        let sse = concat!(
            "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"id\":\"c1\",\"choices\":[],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":30,\"total_tokens\":150,\"prompt_tokens_details\":{\"cached_tokens\":40}}}\n\n",
            "data: [DONE]\n\n",
        );
        let (body, obs, row) = run_compat_stream("compat-usage-chunk", sse, false).await;
        assert_eq!(body["stream"], serde_json::json!(true), "{body}");
        assert_eq!(
            body["stream_options"]["include_usage"],
            serde_json::json!(true),
            "{body}"
        );
        assert_eq!(obs.input_tokens, Some(120));
        assert_eq!(obs.output_tokens, Some(30));
        assert_eq!(obs.cache_read_tokens, Some(40));
        assert!(obs.unknown_reason.is_none());
        // (120 - 40)*1.0 + 40*0.25 + 30*2.0 = 150 USD per million = 150_000 nanos.
        assert_eq!(
            row,
            (
                Some(120),
                Some(30),
                Some(40),
                "complete".to_owned(),
                None,
                Some(150_000),
            )
        );
    }

    #[tokio::test]
    async fn openai_compat_stream_without_usage_settles_unknown() {
        let sse = concat!(
            "data: {\"id\":\"c2\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hi\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c2\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let (body, obs, row) = run_compat_stream("compat-no-usage", sse, false).await;
        assert_eq!(
            body["stream_options"]["include_usage"],
            serde_json::json!(true),
            "{body}"
        );
        assert_eq!(obs.input_tokens, None);
        assert_eq!(obs.output_tokens, None);
        assert_eq!(obs.unknown_reason.as_deref(), Some("no usage returned"));
        assert_eq!(
            row,
            (
                None,
                None,
                None,
                "unknown".to_owned(),
                Some("no usage returned".to_owned()),
                None,
            )
        );
    }

    #[tokio::test]
    async fn openai_compat_stream_usage_on_content_chunk_records_tokens() {
        // Case 1: usage rides on the last content chunk (finish_reason: null), before a separate finish chunk.
        let sse_content = concat!(
            "data: {\"id\":\"c3\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"finish_reason\":null}],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":30,\"total_tokens\":150,\"prompt_tokens_details\":{\"cached_tokens\":40}}}\n\n",
            "data: {\"id\":\"c3\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let (body, obs, row) = run_compat_stream("compat-usage-content", sse_content, true).await;
        assert_eq!(
            body["stream_options"]["include_usage"],
            serde_json::json!(true),
            "{body}"
        );
        assert_eq!(obs.input_tokens, Some(120));
        assert_eq!(obs.output_tokens, Some(30));
        assert_eq!(obs.cache_read_tokens, Some(40));
        assert_eq!(
            row,
            (
                Some(120),
                Some(30),
                Some(40),
                "complete".to_owned(),
                None,
                Some(150_000),
            )
        );

        // Case 2: trailing usage chunk wrapped in an empty-delta choice with finish_reason: null (proxy/LiteLLM shape).
        let sse_trailing_choice = concat!(
            "data: {\"id\":\"c4\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c4\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"id\":\"c4\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":null}],\"usage\":{\"prompt_tokens\":200,\"completion_tokens\":50,\"total_tokens\":250,\"prompt_tokens_details\":{\"cached_tokens\":80}}}\n\n",
            "data: [DONE]\n\n",
        );
        let (body2, obs2, row2) =
            run_compat_stream("compat-usage-trailing-choice", sse_trailing_choice, true).await;
        assert_eq!(
            body2["stream_options"]["include_usage"],
            serde_json::json!(true),
            "{body2}"
        );
        assert_eq!(obs2.input_tokens, Some(200));
        assert_eq!(obs2.output_tokens, Some(50));
        assert_eq!(obs2.cache_read_tokens, Some(80));
        // (200 - 80)*1.0 + 80*0.25 + 50*2.0 = 240 USD per million = 240_000 nanos.
        assert_eq!(
            row2,
            (
                Some(200),
                Some(50),
                Some(80),
                "complete".to_owned(),
                None,
                Some(240_000),
            )
        );
    }

    /// 01a25c7c-8688 live probe on `anthropic/claude-opus-5-5` using this Mac's
    /// real theuth Anthropic route and real thinking settings.
    /// Run manually with:
    /// `cargo test -p agent --lib backend::tests::live_probe_keep_warm_opus_5_5 -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "live Anthropic API probe (bills real tokens; run explicitly)"]
    async fn live_probe_keep_warm_opus_5_5() {
        use genai::chat::{ChatMessage, ReasoningEffort, Tool};

        let data_dir = std::env::var_os("THEUTH_DATA_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(std::path::PathBuf::from)
                    .expect("HOME")
                    .join(".theuth")
            });

        // Open vault without hanging an unsigned binary on macOS Keychain unless opted in.
        let key_store = if std::env::var_os("THEUTH_PROBE_KEYCHAIN").is_some() {
            secrets::KeyStore::Auto
        } else {
            secrets::KeyStore::File
        };
        let vault = match secrets::Vault::open(&data_dir, key_store).await {
            Ok(v) => Some(std::sync::Arc::new(v)),
            Err(e) => {
                eprintln!("[probe] vault not opened ({e}); falling back to oauth/env");
                None
            }
        };
        let gateways = crate::providers::load(&data_dir, vault.as_deref());
        let mut auth = Auth::stub(&data_dir);
        auth.oauth = oauth::Store::new(&data_dir).with_grants(
            vault
                .clone()
                .map(|v| v as std::sync::Arc<dyn oauth::Grants>),
        );
        auth.set_vault(vault);
        *auth.gateways.write().unwrap() = gateways;
        *auth.instances.write().unwrap() = crate::providers::accounts(&data_dir);
        let shutdown = tokio_util::sync::CancellationToken::new();
        crate::claude_code::start(&data_dir, auth.clone(), shutdown.clone());

        let catalog = models::Catalog::load(&data_dir);
        let configured = crate::supervisor::configured(auth.clone());
        let resolved = catalog
            .resolve("anthropic/claude-opus-5-5", &*configured)
            .expect("resolve anthropic/claude-opus-5-5");
        let client = crate::supervisor::client(auth.clone()).expect("build genai client");
        let backend = Backend::for_model(&resolved, &client, &auth);
        let subscription = backend.is_anthropic_subscription(&resolved);
        let transport = backend.transport(&resolved).await.expect("transport");
        eprintln!(
            "[probe] model={} genai={} transport={:?} subscription={}",
            resolved.id, resolved.genai, transport, subscription
        );

        // Read effort from ~/.theuth/config.yaml if set, else default_effort.
        let cfg_effort = std::fs::read_to_string(data_dir.join("config.yaml"))
            .ok()
            .and_then(|s| serde_yaml::from_str::<serde_yaml::Value>(&s).ok())
            .and_then(|v| v.get("agent")?.get("effort")?.as_str().map(str::to_owned));
        let effort = cfg_effort
            .as_deref()
            .and_then(|e| match e {
                "off" | "none" | "zero" => Some(ReasoningEffort::Zero),
                "minimal" => Some(ReasoningEffort::Minimal),
                "low" => Some(ReasoningEffort::Low),
                "medium" => Some(ReasoningEffort::Medium),
                "high" => Some(ReasoningEffort::High),
                "xhigh" => Some(ReasoningEffort::XHigh),
                "max" => Some(ReasoningEffort::Max),
                _ => None,
            })
            .or_else(|| crate::frame::default_effort(&resolved))
            .unwrap_or(ReasoningEffort::Medium);
        eprintln!(
            "[probe] configured_effort={:?} effective_effort={:?}",
            cfg_effort, effort
        );

        let session = SessionId::new();
        let nonce = uuid::Uuid::now_v7().to_string();
        let system = format!(
            "{}\n\nProbe session nonce: {nonce}\nReply concisely when asked.",
            crate::frame::THEUTH_HEADER
        );
        let tools = vec![
            Tool::new("echo_probe")
                .with_description("Echoes a probe payload.")
                .with_schema(serde_json::json!({
                    "type": "object",
                    "properties": { "text": { "type": "string" } },
                    "required": ["text"]
                })),
        ];

        // ~6,000 tokens (~24 KB) of deterministic non-trivial prose so Anthropic caches it (>4096 token Opus min).
        let mut corpus = String::with_capacity(26_000);
        corpus.push_str(&format!("Keep-warm cache probe corpus ({nonce}).\n\n"));
        for i in 0..220 {
            corpus.push_str(&format!(
                "Paragraph {i:03}: In distributed systems engineering, cache coherence protocols \
                 coordinate invalidation and refresh across memory hierarchies, avoiding redundant \
                 prefix recomputation during idle periods between scheduled agent wakes (ref {nonce}-{i:03}).\n"
            ));
        }
        corpus.push_str("\nReply with the single word: READY");

        let user1 = ChatMessage::user(corpus);
        let history1 = vec![user1.clone()];

        // ---- Request 1: Priming call (1h tail tier, stream: true, matching real theuth turn) ----
        let frame1 = crate::frame::Frame {
            tools: &tools,
            system: &system,
            head: None,
            history: &history1,
            trailer: None,
            vision: true,
            strip_reasoning: false,
            max_tokens: Some(4096),
        };
        let (req1, opts1) = frame1.request_with_tier(
            Transport::Anthropic,
            session,
            Some(effort.clone()),
            crate::frame::TailCacheTier::OneHour,
        );
        // Capture raw SSE frames for verbatim usage reporting.
        let sse_usage1 = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        struct UsageCapture(std::sync::Arc<parking_lot::Mutex<Vec<String>>>);
        impl ChatFrameSink for UsageCapture {
            fn on_frame(&self, _ctx: &FrameCtx, frame: RawFrameRef<'_>) {
                if frame.data.contains("\"usage\"") {
                    self.0.lock().push(frame.data.to_owned());
                }
            }
            fn on_end(&self, _ctx: &FrameCtx, _end: &StreamEnd) {}
            fn on_error(&self, _ctx: &FrameCtx, _err: &genai::Error) {}
            fn on_response(
                &self,
                _ctx: &FrameCtx,
                _status: reqwest::StatusCode,
                _headers: &reqwest::header::HeaderMap,
            ) {
            }
        }
        let opts1 =
            opts1.with_raw_frame_sink_arc(std::sync::Arc::new(UsageCapture(sse_usage1.clone())));
        let mut s1 = backend
            .stream(&resolved, req1, &opts1, session)
            .await
            .expect("priming stream open");
        let mut end1 = None;
        while let Some(ev) = s1.next().await {
            if let ChatStreamEvent::End(e) = ev.expect("priming stream event") {
                end1 = Some(e);
            }
        }
        let end1 = end1.expect("priming StreamEnd");
        let reply1_text = end1
            .captured_texts()
            .map(|t| t.concat())
            .unwrap_or_default();
        eprintln!("[probe] CALL 1 (priming) reply={:?}", reply1_text);
        eprintln!("[probe] CALL 1 normalized usage={:?}", end1.captured_usage);
        for raw in sse_usage1.lock().iter() {
            eprintln!("[probe] CALL 1 raw sse usage frame: {raw}");
        }

        // ---- Request 2: Keep-warm ping (max_tokens: 0, stream: false, exact same frame/thinking/effort) ----
        let frame2 = crate::frame::Frame {
            tools: &tools,
            system: &system,
            head: None,
            history: &history1,
            trailer: None,
            vision: true,
            strip_reasoning: false,
            max_tokens: Some(0),
        };
        let (req2, opts2) = frame2.request_with_tier(
            Transport::Anthropic,
            session,
            Some(effort.clone()),
            crate::frame::TailCacheTier::OneHour,
        );
        let opts2 = opts2.with_capture_raw_body(true);
        let ping_res = backend
            .chat_once_with_context(&resolved, req2, &opts2, session, None)
            .await;
        match ping_res {
            Ok(resp) => {
                eprintln!("[probe] CALL 2 (max_tokens=0 ping) ACCEPTED!");
                eprintln!("[probe] CALL 2 stop_reason={:?}", resp.stop_reason);
                eprintln!("[probe] CALL 2 normalized usage={:?}", resp.usage);
                if let Some(raw) = &resp.captured_raw_body {
                    eprintln!("[probe] CALL 2 raw usage={}", raw["usage"]);
                }
            }
            Err(err0) => {
                eprintln!("[probe] CALL 2 (max_tokens=0 ping) REFUSED VERBATIM: {err0}");
                // Fallback probe with max_tokens: 1
                let frame2b = crate::frame::Frame {
                    tools: &tools,
                    system: &system,
                    head: None,
                    history: &history1,
                    trailer: None,
                    vision: true,
                    strip_reasoning: false,
                    max_tokens: Some(1),
                };
                let (req2b, opts2b) = frame2b.request_with_tier(
                    Transport::Anthropic,
                    session,
                    Some(effort.clone()),
                    crate::frame::TailCacheTier::OneHour,
                );
                let opts2b = opts2b.with_capture_raw_body(true);
                match backend
                    .chat_once_with_context(&resolved, req2b, &opts2b, session, None)
                    .await
                {
                    Ok(resp) => {
                        eprintln!("[probe] CALL 2b (max_tokens=1 fallback) ACCEPTED!");
                        eprintln!("[probe] CALL 2b stop_reason={:?}", resp.stop_reason);
                        eprintln!("[probe] CALL 2b normalized usage={:?}", resp.usage);
                        if let Some(raw) = &resp.captured_raw_body {
                            eprintln!("[probe] CALL 2b raw usage={}", raw["usage"]);
                        }
                    }
                    Err(err1) => {
                        eprintln!("[probe] CALL 2b (max_tokens=1 fallback) ALSO FAILED: {err1}");
                    }
                }
            }
        }

        // ---- Request 3: Following real turn (U1, A1, U2) ----
        let assistant1 = ChatMessage::assistant(if reply1_text.trim().is_empty() {
            "READY".to_owned()
        } else {
            reply1_text
        });
        let history3 = vec![
            user1,
            assistant1,
            ChatMessage::user("Reply with the single word: OK"),
        ];
        let frame3 = crate::frame::Frame {
            tools: &tools,
            system: &system,
            head: None,
            history: &history3,
            trailer: None,
            vision: true,
            strip_reasoning: false,
            max_tokens: Some(4096),
        };
        let (req3, opts3) = frame3.request_with_tier(
            Transport::Anthropic,
            session,
            Some(effort.clone()),
            crate::frame::TailCacheTier::OneHour,
        );
        let sse_usage3 = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let opts3 =
            opts3.with_raw_frame_sink_arc(std::sync::Arc::new(UsageCapture(sse_usage3.clone())));
        let mut s3 = backend
            .stream(&resolved, req3, &opts3, session)
            .await
            .expect("call 3 stream open");
        let mut end3 = None;
        while let Some(ev) = s3.next().await {
            if let ChatStreamEvent::End(e) = ev.expect("call 3 stream event") {
                end3 = Some(e);
            }
        }
        let end3 = end3.expect("call 3 StreamEnd");
        eprintln!(
            "[probe] CALL 3 (next real turn) reply={:?}",
            end3.captured_texts().map(|t| t.concat())
        );
        eprintln!("[probe] CALL 3 normalized usage={:?}", end3.captured_usage);
        for raw in sse_usage3.lock().iter() {
            eprintln!("[probe] CALL 3 raw sse usage frame: {raw}");
        }

        shutdown.cancel();
    }

    #[tokio::test]
    async fn openai_api_key_routes_reasoning_models_to_responses_and_chat_models_to_chat() {
        let scratch = crate::test_dir("openai-responses-routing");
        let vault = std::sync::Arc::new(
            secrets::Vault::open(scratch.path(), secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        vault
            .set("openai", "sk-test-openai", None, "test")
            .await
            .unwrap();
        let auth = Auth::stub(scratch.path());
        auth.set_vault(Some(vault));
        let shared = crate::supervisor::client(auth.clone()).unwrap();
        let backend = Backend::Genai {
            client: shared.clone(),
            auth: auth.clone(),
        };
        let cat = catalog();

        for (id, want_kind, want_transport) in [
            (
                "openai/gpt-6.3-astra",
                AdapterKind::OpenAIResp,
                Transport::OpenAiResp,
            ),
            (
                "openai/gpt-5.4",
                AdapterKind::OpenAIResp,
                Transport::OpenAiResp,
            ),
            ("openai/o3", AdapterKind::OpenAIResp, Transport::OpenAiResp),
            (
                "openai/gpt-6.9-astra-preview",
                AdapterKind::OpenAIResp,
                Transport::OpenAiResp,
            ),
            (
                "openai/gpt-4o-mini",
                AdapterKind::OpenAI,
                Transport::OpenAiLike,
            ),
        ] {
            let resolved = cat.resolve(id, &|_| true).unwrap();
            let call = genai_request(&shared, &resolved, &auth).await.unwrap();
            assert_eq!(call.kind, want_kind, "{id}");
            assert_eq!(call.target.model.adapter_kind, want_kind, "{id}");
            assert_eq!(call.target.endpoint.base_url(), OPENAI_API, "{id}");
            assert!(
                matches!(&call.target.auth, AuthData::Key(k) if k == "sk-test-openai"),
                "{id}: {:?}",
                call.target.auth
            );
            assert_eq!(
                backend.transport(&resolved).await.unwrap(),
                want_transport,
                "{id}"
            );
        }

        // Explicit `openai_resp::` namespace also resolves the `openai` vault key.
        let direct = shared
            .resolve_service_target("openai_resp::gpt-6.3-astra")
            .await
            .unwrap();
        assert_eq!(direct.model.adapter_kind, AdapterKind::OpenAIResp);
        assert!(matches!(&direct.auth, AuthData::Key(k) if k == "sk-test-openai"));

        // Third-party gateway stays Chat Completions even for a reasoning model slug.
        let (gw_target, gw_transport) =
            gateway_route("https://gateway.example/v1/", None, "gpt-6.3-astra", None).await;
        assert_eq!(gw_target.model.adapter_kind, AdapterKind::OpenAI);
        assert_eq!(gw_transport, Transport::OpenAiLike);
    }

    #[test]
    fn effort_off_mapping_respects_catalog_and_adapters() {
        let cat = catalog();
        let r = |id: &str| cat.resolve(id, &|_| true).unwrap();

        // Models without `"none"` clamp to lowest supported (`minimal` / `low`) or omit.
        assert!(matches!(
            resolve_effort_for_wire(
                &r("openai/gpt-6.3-astra"),
                AdapterKind::OpenAIResp,
                Some(ReasoningEffort::Zero)
            ),
            Some(ReasoningEffort::Low)
        ));
        assert!(matches!(
            resolve_effort_for_wire(
                &r("openai/gpt-6.3-astra"),
                AdapterKind::OpenAIResp,
                Some(ReasoningEffort::High)
            ),
            Some(ReasoningEffort::High)
        ));
        assert!(matches!(
            resolve_effort_for_wire(
                &r("openai/gpt-5"),
                AdapterKind::OpenAIResp,
                Some(ReasoningEffort::Zero)
            ),
            Some(ReasoningEffort::Minimal)
        ));
        assert!(matches!(
            resolve_effort_for_wire(
                &r("openai/gpt-5.4"),
                AdapterKind::OpenAIResp,
                Some(ReasoningEffort::Zero)
            ),
            Some(ReasoningEffort::Zero)
        ));
        assert!(
            resolve_effort_for_wire(
                &r("openai/gpt-5.4-pro"),
                AdapterKind::OpenAIResp,
                Some(ReasoningEffort::Zero)
            )
            .is_none()
        );
        assert!(
            resolve_effort_for_wire(
                &r("openai/gpt-4o-mini"),
                AdapterKind::OpenAI,
                Some(ReasoningEffort::Zero)
            )
            .is_none()
        );

        // Unlisted model keeps Zero until a runtime 400 triggers fallback.
        let unlisted = Resolved {
            id: "openai/unlisted-model-effort-test".into(),
            genai: "openai::unlisted-model-effort-test".into(),
            provider: Some("openai".into()),
            model: None,
        };
        assert!(matches!(
            resolve_effort_for_wire(
                &unlisted,
                AdapterKind::OpenAIResp,
                Some(ReasoningEffort::Zero)
            ),
            Some(ReasoningEffort::Zero)
        ));

        // Non-OpenAI adapters keep `Zero` untouched (Anthropic `disabled`, Ollama `think: false`).
        assert!(matches!(
            resolve_effort_for_wire(
                &r("anthropic/claude-opus-5-5"),
                AdapterKind::Anthropic,
                Some(ReasoningEffort::Zero)
            ),
            Some(ReasoningEffort::Zero)
        ));
    }

    #[tokio::test]
    async fn chat_completions_400_use_responses_retries_on_responses_and_remembers() {
        use wiremock::matchers::path;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": {
                    "message": "Function tools with reasoning_effort are not supported for gpt-6.3-astra in /v1/chat/completions. To use function tools, use /v1/responses or set reasoning_effort to 'none'.",
                    "type": "invalid_request_error"
                }
            })))
            .mount(&server)
            .await;
        let resp_sse = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2,\"total_tokens\":12}}}\n\n",
        );
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(resp_sse, "text/event-stream"))
            .mount(&server)
            .await;

        let dir = crate::test_dir("responses-400-fallback");
        let auth = Auth::stub(dir.path());
        auth.gateways.write().unwrap().insert(
            "resp-gw".into(),
            Gateway {
                base_url: format!("{}/v1/", server.uri()),
                key: "gw-key".into(),
                runtime: None,
                protocol: None,
            },
        );
        let backend = Backend::Genai {
            client: Client::new().unwrap(),
            auth,
        };
        let resolved = Resolved {
            id: "resp-gw/gpt-6.3-astra-fallback-test".into(),
            genai: "resp-gw::gpt-6.3-astra-fallback-test".into(),
            provider: Some("resp-gw".into()),
            model: None,
        };
        assert_eq!(
            backend.transport(&resolved).await.unwrap(),
            Transport::OpenAiLike
        );

        let tool = genai::chat::Tool::new("ping")
            .with_description("Ping tool")
            .with_schema(serde_json::json!({"type": "object", "properties": {}}));
        let req = ChatRequest::new(vec![ChatMessage::user("hi")])
            .with_system("be concise")
            .with_tools(vec![tool.clone()]);
        let opts = ChatOptions::default()
            .with_reasoning_effort(ReasoningEffort::High)
            .with_capture_content(true);

        let mut s = backend
            .stream(&resolved, req, &opts, SessionId::new())
            .await
            .expect("400 should trigger Responses fallback");
        let mut got_end = false;
        while let Some(ev) = s.next().await {
            if let ChatStreamEvent::End(_) = ev.expect("stream event") {
                got_end = true;
            }
        }
        assert!(got_end, "expected StreamEnd from Responses fallback");

        // Remembered for the process lifetime: transport is now OpenAiResp.
        assert_eq!(
            backend.transport(&resolved).await.unwrap(),
            Transport::OpenAiResp
        );

        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 2, "expected chat/completions then responses");
        assert_eq!(reqs[0].url.path(), "/v1/chat/completions");
        assert_eq!(reqs[1].url.path(), "/v1/responses");
        let resp_body: serde_json::Value = serde_json::from_slice(&reqs[1].body).unwrap();
        assert_eq!(resp_body["reasoning"]["effort"], "high", "{resp_body}");
        assert_eq!(resp_body["instructions"], "", "{resp_body}");
        assert_eq!(resp_body["input"][0]["role"], "system", "{resp_body}");
        assert!(resp_body["tools"].is_array(), "{resp_body}");

        // Second call goes straight to /v1/responses without touching /v1/chat/completions.
        let req2 = ChatRequest::new(vec![ChatMessage::user("again")])
            .with_system("be concise")
            .with_tools(vec![tool]);
        let mut s2 = backend
            .stream(&resolved, req2, &opts, SessionId::new())
            .await
            .expect("remembered Responses route");
        while let Some(ev) = s2.next().await {
            ev.expect("stream2 event");
        }
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(
            reqs.len(),
            3,
            "second call should hit /v1/responses directly"
        );
        assert_eq!(reqs[2].url.path(), "/v1/responses");
    }

    #[tokio::test]
    async fn unsupported_none_effort_400_retries_with_effort_omitted_and_remembers() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wiremock::matchers::path;

        let server = MockServer::start().await;
        let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<serde_json::Value>::new()));
        let seen_clone = seen.clone();
        let attempt = std::sync::Arc::new(AtomicUsize::new(0));
        let attempt_clone = attempt.clone();
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(move |req: &wiremock::Request| {
                let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                seen_clone.lock().push(body.clone());
                let n = attempt_clone.fetch_add(1, Ordering::SeqCst);
                if body.get("reasoning_effort").and_then(|v| v.as_str()) == Some("none") {
                    ResponseTemplate::new(400).set_body_json(serde_json::json!({
                        "error": {
                            "message": "'reasoning_effort' does not support 'none' with this model. Supported values are: 'low', 'medium', 'high', and 'xhigh'."
                        }
                    }))
                } else {
                    let sse = format!(
                        "data: {{\"id\":\"c{n}\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"ok\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
                    );
                    ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
                }
            })
            .mount(&server)
            .await;

        let dir = crate::test_dir("none-effort-400-fallback");
        let auth = Auth::stub(dir.path());
        auth.gateways.write().unwrap().insert(
            "none-gw".into(),
            Gateway {
                base_url: format!("{}/v1/", server.uri()),
                key: "gw-key".into(),
                runtime: None,
                protocol: None,
            },
        );
        let backend = Backend::Genai {
            client: Client::new().unwrap(),
            auth,
        };
        let resolved = Resolved {
            id: "none-gw/no-none-effort-test".into(),
            genai: "none-gw::no-none-effort-test".into(),
            provider: Some("none-gw".into()),
            model: None,
        };

        let opts = ChatOptions::default().with_reasoning_effort(ReasoningEffort::Zero);
        let mut s = backend
            .stream(
                &resolved,
                ChatRequest::new(vec![ChatMessage::user("hi")]),
                &opts,
                SessionId::new(),
            )
            .await
            .expect("400 should trigger effort-omitted retry");
        while let Some(ev) = s.next().await {
            ev.expect("stream event");
        }
        {
            let bodies = seen.lock();
            assert_eq!(bodies.len(), 2);
            assert_eq!(bodies[0]["reasoning_effort"], "none");
            assert!(
                bodies[1].get("reasoning_effort").is_none(),
                "retry must omit reasoning_effort: {}",
                bodies[1]
            );
        }

        // Second call remembers and omits `reasoning_effort` on the first try.
        let mut s2 = backend
            .stream(
                &resolved,
                ChatRequest::new(vec![ChatMessage::user("again")]),
                &opts,
                SessionId::new(),
            )
            .await
            .expect("remembered no-none model");
        while let Some(ev) = s2.next().await {
            ev.expect("stream2 event");
        }
        let bodies = seen.lock();
        assert_eq!(bodies.len(), 3);
        assert!(bodies[2].get("reasoning_effort").is_none(), "{}", bodies[2]);
    }

    #[tokio::test]
    #[ignore = "live network check against api.openai.com using local vault/env key"]
    async fn live_probe_gpt_6_3_astra_responses_and_effort_off() {
        use genai::chat::Tool;

        let data_dir = std::env::var_os("THEUTH_DATA_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(std::path::PathBuf::from)
                    .expect("HOME")
                    .join(".theuth")
            });
        let key_store = if std::env::var_os("THEUTH_PROBE_KEYCHAIN").is_some() {
            secrets::KeyStore::Auto
        } else {
            secrets::KeyStore::File
        };
        let vault = match secrets::Vault::open(&data_dir, key_store).await {
            Ok(v) => Some(std::sync::Arc::new(v)),
            Err(e) => {
                eprintln!("[astra-probe] vault not opened ({e}); falling back to env");
                None
            }
        };
        let gateways = crate::providers::load(&data_dir, vault.as_deref());
        let mut auth = Auth::stub(&data_dir);
        auth.oauth = oauth::Store::new(&data_dir).with_grants(
            vault
                .clone()
                .map(|v| v as std::sync::Arc<dyn oauth::Grants>),
        );
        auth.set_vault(vault);
        *auth.gateways.write().unwrap() = gateways;
        *auth.instances.write().unwrap() = crate::providers::accounts(&data_dir);

        let has_key = auth.key("openai").is_some()
            || std::env::var_os("OPENAI_API_KEY").is_some_and(|v| !v.is_empty());
        let has_login = auth.login("openai");
        eprintln!("[astra-probe] openai has_key={has_key} has_login={has_login}");
        assert!(
            has_key || has_login,
            "no OpenAI API key in vault/env and no OpenAI login"
        );

        let catalog = models::Catalog::load(&data_dir);
        let configured = crate::supervisor::configured(auth.clone());
        let resolved = catalog
            .resolve("openai/gpt-6.3-astra", &*configured)
            .expect("resolve openai/gpt-6.3-astra");
        let client = crate::supervisor::client(auth.clone()).expect("build genai client");
        let backend = Backend::for_model(&resolved, &client, &auth);
        let transport = backend.transport(&resolved).await.expect("transport");
        eprintln!(
            "[astra-probe] model={} transport={:?}",
            resolved.id, transport
        );
        assert_eq!(transport, Transport::OpenAiResp);

        let tools = vec![
            Tool::new("echo_probe")
                .with_description("Echoes a short string.")
                .with_schema(serde_json::json!({
                    "type": "object",
                    "properties": { "text": { "type": "string" } },
                    "required": ["text"]
                })),
        ];

        for (label, effort) in [
            ("effort=high", ReasoningEffort::High),
            ("effort=off", ReasoningEffort::Zero),
        ] {
            let history = vec![ChatMessage::user("Reply with the single word: OK")];
            let frame = crate::frame::Frame {
                tools: &tools,
                system: "Be concise.",
                head: None,
                history: &history,
                trailer: None,
                vision: true,
                strip_reasoning: false,
                max_tokens: Some(1024),
            };
            let session = SessionId::new();
            let (req, opts) = frame.request(transport, session, Some(effort));
            let mut s = backend
                .stream(&resolved, req, &opts, session)
                .await
                .unwrap_or_else(|e| panic!("[astra-probe] {label} failed: {e}"));
            let mut got_end = None;
            while let Some(ev) = s.next().await {
                if let ChatStreamEvent::End(end) =
                    ev.unwrap_or_else(|e| panic!("[astra-probe] {label} stream err: {e}"))
                {
                    got_end = Some(end);
                }
            }
            let end = got_end.unwrap_or_else(|| panic!("[astra-probe] {label} ended without End"));
            eprintln!(
                "[astra-probe] {label} http=200 text={:?} usage={:?}",
                end.captured_texts().map(|t| t.concat()),
                end.captured_usage
            );
        }
    }
}
