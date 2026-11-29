//! Harness-native mid-turn steering without `session/cancel`.
//!
//! Supported mechanisms (detected from `initialize` response metadata and
//! `agentInfo`):
//! 1. **ACP `_session/steering` extension** ([`NativeSteer::ExtensionMethod`]):
//!    Advertised via top-level `InitializeResponse._meta.steering.supported: true`
//!    (and checked defensively under `agentCapabilities._meta.steering.supported`).
//!    Shipped by `codex-acp` and `claude-agent-acp` (≥ 0.113). Sends a
//!    `_session/steering` request with `{ sessionId, prompt, _meta: { steering: {
//!    idleBehavior: "promptRequired" } } }` while the active `session/prompt`
//!    keeps running.
//! 2. **Claude prompt queueing** ([`NativeSteer::ClaudePromptQueueing`]):
//!    Advertised via `agentCapabilities._meta.claudeCode.promptQueueing: true`
//!    on `claude-agent-acp` v1 builds that do not advertise `_session/steering`.
//!    Sends a concurrent `session/prompt` without cancelling the active turn.
//! 3. **Antigravity CLI concurrent prompt** ([`NativeSteer::AntigravityConcurrentPrompt`]):
//!    Built-in `agy acp` (≥ 1.5.0, `agentInfo.name == "Antigravity ACP Server"`)
//!    accepts a second `session/prompt` while a turn runs and steers that turn
//!    instead of cancelling it.

use agent_client_protocol::schema::v1::{ContentBlock, InitializeResponse, Meta, SessionId};
use agent_client_protocol::{Agent, ConnectionTo, UntypedMessage};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::agents::SteerMode;
use crate::antigravity::{self, Probe, Variant};
use crate::harness::Turn;

/// JSON-RPC method name for the pre-standard ACP steering extension.
pub const STEER_EXTENSION_METHOD: &str = "_session/steering";

/// Harness-native mid-turn steering mechanism detected at `initialize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeSteer {
    /// Pre-standard `_session/steering` extension request (`codex-acp`,
    /// `claude-agent-acp`).
    ExtensionMethod,
    /// Concurrent `session/prompt` queued by `claude-agent-acp`
    /// (`agentCapabilities._meta.claudeCode.promptQueueing: true`).
    ClaudePromptQueueing,
    /// Concurrent `session/prompt` steering in Google Antigravity CLI
    /// (`agy acp` ≥ 1.5.0).
    AntigravityConcurrentPrompt,
}

/// Resolved effective steering behaviour after combining a configured
/// [`SteerMode`] with what the connected harness actually supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectiveSteer {
    /// Deliver mid-turn input natively without `session/cancel`.
    Native(NativeSteer),
    /// Cancel in-flight turn (`session/cancel`) and re-prompt.
    Interrupt,
    /// Hold input in the queue until the current turn returns.
    Queue,
}

/// Outcome returned by `_session/steering`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteerOutcome {
    /// The message joined the running turn; the original `session/prompt`
    /// remains active and will settle when the steered turn completes.
    Injected,
    /// No turn was running so the adapter started a new turn directly.
    StartedNewTurn,
    /// No turn could accept input (`idleBehavior: "promptRequired"`); the
    /// message was not consumed and should be submitted via `session/prompt`.
    PromptRequired,
    /// The adapter returned `{ outcome: "failed" }` (or an unknown outcome).
    Failed(String),
}

/// Dispatch handle returned by [`crate::Harness::steer`].
pub enum SteerDelivery {
    /// `_session/steering` RPC future — resolves promptly with [`SteerOutcome`]
    /// while the active turn's `session/prompt` keeps running.
    Extension(BoxFuture<'static, Result<SteerOutcome, String>>),
    /// Concurrent `session/prompt` future — tracks completion of the steered
    /// work without sending `session/cancel`.
    ConcurrentPrompt(Turn),
}

/// Detect native mid-turn steering support from an `initialize` response (and
/// optional launch command/args for Antigravity CLI detection).
#[must_use]
pub fn detect(
    init: &InitializeResponse,
    command: Option<&str>,
    args: &[String],
) -> Option<NativeSteer> {
    if has_steering_extension(init.meta.as_ref())
        || has_steering_extension(init.agent_capabilities.meta.as_ref())
    {
        return Some(NativeSteer::ExtensionMethod);
    }
    if has_claude_prompt_queueing(init.agent_capabilities.meta.as_ref())
        || has_claude_prompt_queueing(init.meta.as_ref())
    {
        return Some(NativeSteer::ClaudePromptQueueing);
    }
    let agent_name = init.agent_info.as_ref().map(|a| a.name.as_str());
    let agent_version = init.agent_info.as_ref().map(|a| a.version.as_str());
    if antigravity::detect(Probe {
        command,
        args,
        agent_name,
        agent_version,
        ..Default::default()
    }) == Some(Variant::Cli)
    {
        // `agy acp` introduced concurrent-prompt steering in 1.5.0. If a
        // version string is present and parses below 1.5.0, do not claim support.
        let version_ok = agent_version
            .and_then(antigravity::parse_version)
            .is_none_or(|v| v >= antigravity::MIN_NATIVE_STEER_VERSION);
        if version_ok {
            return Some(NativeSteer::AntigravityConcurrentPrompt);
        }
    }
    None
}

fn has_steering_extension(meta: Option<&Meta>) -> bool {
    meta.and_then(|m| m.get("steering"))
        .and_then(|s| s.get("supported"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn has_claude_prompt_queueing(meta: Option<&Meta>) -> bool {
    meta.and_then(|m| m.get("claudeCode"))
        .and_then(|c| c.get("promptQueueing"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// Resolve the effective steer behaviour for an explicit or default
/// [`SteerMode`] against the detected [`NativeSteer`] capability.
///
/// [`SteerMode::Native`] falls back to [`EffectiveSteer::Interrupt`] when the
/// harness does not support native steering.
#[must_use]
pub const fn resolve_effective(mode: SteerMode, native: Option<NativeSteer>) -> EffectiveSteer {
    match (mode, native) {
        (SteerMode::Native, Some(mech)) => EffectiveSteer::Native(mech),
        (SteerMode::Native, None) | (SteerMode::Interrupt, _) => EffectiveSteer::Interrupt,
        (SteerMode::Queue, _) => EffectiveSteer::Queue,
    }
}

/// Default effective steer behaviour for an entry given its optional explicit
/// `steer:` setting, Antigravity variant (if any), and detected native
/// steering capability.
///
/// When `explicit` is `None`:
/// - Uses [`EffectiveSteer::Native`] whenever supported.
/// - Otherwise falls back to [`EffectiveSteer::Queue`] for Antigravity
///   (legacy or pre-1.5.0 CLI) and [`EffectiveSteer::Interrupt`] for all other
///   harnesses.
#[must_use]
pub const fn resolve_for_entry(
    explicit: Option<SteerMode>,
    antigravity: Option<Variant>,
    native: Option<NativeSteer>,
) -> EffectiveSteer {
    match explicit {
        Some(mode) => resolve_effective(mode, native),
        None => match (native, antigravity) {
            (Some(mech), _) => EffectiveSteer::Native(mech),
            (None, Some(Variant::Legacy | Variant::Cli)) => EffectiveSteer::Queue,
            (None, None) => EffectiveSteer::Interrupt,
        },
    }
}

/// Build the `_session/steering` JSON-RPC request payload.
///
/// Uses `_meta.steering.idleBehavior = "promptRequired"` so if the active turn
/// finishes right before the steer arrives, the adapter returns
/// `promptRequired` instead of starting an untracked turn.
pub fn build_extension_request(session: &SessionId, text: String) -> Result<UntypedMessage, String> {
    let prompt = vec![ContentBlock::from(text)];
    let params = json!({
        "sessionId": session.0,
        "prompt": prompt,
        "_meta": {
            "steering": {
                "idleBehavior": "promptRequired"
            }
        }
    });
    UntypedMessage::new(STEER_EXTENSION_METHOD, params).map_err(|e| e.to_string())
}

/// Parse the JSON result of a `_session/steering` response.
#[must_use]
pub fn parse_extension_outcome(value: &Value) -> SteerOutcome {
    match value.get("outcome").and_then(Value::as_str) {
        Some("injected") => SteerOutcome::Injected,
        Some("startedNewTurn") => SteerOutcome::StartedNewTurn,
        Some("promptRequired") => SteerOutcome::PromptRequired,
        Some("failed") => {
            let reason = value
                .get("reason")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("steering failed");
            SteerOutcome::Failed(reason.to_owned())
        }
        Some(other) => SteerOutcome::Failed(format!("unknown steering outcome: {other}")),
        None => SteerOutcome::Failed(format!("missing steering outcome: {value}")),
    }
}

/// Send a `_session/steering` extension request on `cx`.
pub fn send_extension_steer(
    cx: ConnectionTo<Agent>,
    session: SessionId,
    text: String,
) -> BoxFuture<'static, Result<SteerOutcome, String>> {
    Box::pin(async move {
        let req = build_extension_request(&session, text)?;
        let resp = cx
            .send_request(req)
            .block_task()
            .await
            .map_err(|e| e.to_string())?;
        Ok(parse_extension_outcome(&resp))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use agent_client_protocol::schema::ProtocolVersion;
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, Implementation, NewSessionResponse, PromptResponse,
        SessionConfigId, SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory,
        SessionConfigSelect, SessionConfigSelectOption, SessionConfigSelectOptions,
        SessionConfigValueId, StopReason,
    };
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    use crate::harness::{Connect, Dialer, Harness, LineDuplex, Transport};

    fn meta_from(v: Value) -> Meta {
        serde_json::from_value(v).expect("meta object")
    }

    #[test]
    fn detect_codex_claude_antigravity_and_fallback() {
        // 1. codex-acp: top-level _meta.steering.supported = true
        let mut codex = InitializeResponse::new(ProtocolVersion::V1);
        codex.agent_info = Some(Implementation::new("@agentclientprotocol/codex-acp", "2.12.1"));
        codex.meta = Some(meta_from(json!({ "steering": { "supported": true } })));
        assert_eq!(detect(&codex, None, &[]), Some(NativeSteer::ExtensionMethod));

        // 2. claude-agent-acp 0.113: advertises both _meta.steering.supported AND
        //    agentCapabilities._meta.claudeCode.promptQueueing -> prefers _session/steering
        let mut claude_new = InitializeResponse::new(ProtocolVersion::V1);
        claude_new.agent_info = Some(Implementation::new(
            "@agentclientprotocol/claude-agent-acp",
            "0.113.0",
        ));
        claude_new.meta = Some(meta_from(json!({ "steering": { "supported": true } })));
        claude_new.agent_capabilities =
            AgentCapabilities::new().meta(meta_from(json!({ "claudeCode": { "promptQueueing": true } })));
        assert_eq!(
            detect(&claude_new, None, &[]),
            Some(NativeSteer::ExtensionMethod)
        );

        // 3. claude-agent-acp with only promptQueueing (no _meta.steering)
        let mut claude_queue = InitializeResponse::new(ProtocolVersion::V1);
        claude_queue.agent_capabilities =
            AgentCapabilities::new().meta(meta_from(json!({ "claudeCode": { "promptQueueing": true } })));
        assert_eq!(
            detect(&claude_queue, None, &[]),
            Some(NativeSteer::ClaudePromptQueueing)
        );

        // 4. agy acp 1.5.20 -> AntigravityConcurrentPrompt
        let mut agy_cli = InitializeResponse::new(ProtocolVersion::V1);
        agy_cli.agent_info = Some(Implementation::new("Antigravity ACP Server", "1.5.20"));
        assert_eq!(
            detect(&agy_cli, None, &[]),
            Some(NativeSteer::AntigravityConcurrentPrompt)
        );

        // 5. agy acp < 1.5.0 -> unsupported
        let mut agy_old = InitializeResponse::new(ProtocolVersion::V1);
        agy_old.agent_info = Some(Implementation::new("Antigravity ACP Server", "1.4.9"));
        assert_eq!(detect(&agy_old, None, &[]), None);

        // 6. Legacy agy_acp_server.par -> unsupported
        let mut agy_legacy = InitializeResponse::new(ProtocolVersion::V1);
        agy_legacy.agent_info = Some(Implementation::new("antigravity-acp", "1.5.2"));
        assert_eq!(
            detect(&agy_legacy, Some("/bin/agy_acp_server.par"), &[]),
            None
        );

        // 7. Generic harness with no steering metadata -> unsupported
        let generic = InitializeResponse::new(ProtocolVersion::V1);
        assert_eq!(detect(&generic, Some("omp"), &["acp".to_owned()]), None);
    }

    #[test]
    fn steer_fallback_and_entry_defaults() {
        // Explicit SteerMode::Native falls back to Interrupt when unsupported
        assert_eq!(
            resolve_effective(SteerMode::Native, Some(NativeSteer::ExtensionMethod)),
            EffectiveSteer::Native(NativeSteer::ExtensionMethod)
        );
        assert_eq!(
            resolve_effective(SteerMode::Native, None),
            EffectiveSteer::Interrupt
        );
        assert_eq!(
            resolve_effective(SteerMode::Interrupt, Some(NativeSteer::ExtensionMethod)),
            EffectiveSteer::Interrupt
        );
        assert_eq!(
            resolve_effective(SteerMode::Queue, Some(NativeSteer::ExtensionMethod)),
            EffectiveSteer::Queue
        );

        // Entry without explicit `steer:`
        assert_eq!(
            resolve_for_entry(None, None, Some(NativeSteer::ExtensionMethod)),
            EffectiveSteer::Native(NativeSteer::ExtensionMethod)
        );
        assert_eq!(
            resolve_for_entry(None, Some(Variant::Cli), Some(NativeSteer::AntigravityConcurrentPrompt)),
            EffectiveSteer::Native(NativeSteer::AntigravityConcurrentPrompt)
        );
        assert_eq!(
            resolve_for_entry(None, Some(Variant::Legacy), None),
            EffectiveSteer::Queue
        );
        assert_eq!(
            resolve_for_entry(None, Some(Variant::Cli), None),
            EffectiveSteer::Queue
        );
        assert_eq!(
            resolve_for_entry(None, None, None),
            EffectiveSteer::Interrupt
        );
    }

    #[test]
    fn extension_outcome_parsing() {
        assert_eq!(
            parse_extension_outcome(&json!({"outcome": "injected"})),
            SteerOutcome::Injected
        );
        assert_eq!(
            parse_extension_outcome(&json!({"outcome": "startedNewTurn"})),
            SteerOutcome::StartedNewTurn
        );
        assert_eq!(
            parse_extension_outcome(&json!({"outcome": "promptRequired", "reason": "noRunningTurn"})),
            SteerOutcome::PromptRequired
        );
        assert_eq!(
            parse_extension_outcome(&json!({"outcome": "failed", "reason": "boom"})),
            SteerOutcome::Failed("boom".to_owned())
        );
    }

    // ---- In-memory fake ACP harness tests --------------------------------

    #[derive(Debug)]
    struct FakeDialer(Mutex<Option<(UnboundedSender<Value>, UnboundedReceiver<String>)>>);

    #[async_trait::async_trait]
    impl Dialer for FakeDialer {
        async fn dial(&self) -> Result<LineDuplex, String> {
            let (tx, rx) = self
                .0
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| "dialled twice".to_owned())?;
            let outgoing = futures::sink::unfold(tx, |tx, line: String| async move {
                let v: Value = serde_json::from_str(&line).expect("valid json from client");
                let _ = tx.send(v);
                Ok::<_, std::io::Error>(tx)
            });
            let incoming = futures::stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|s| (Ok(s), rx))
            });
            Ok(LineDuplex {
                outgoing: Box::pin(outgoing),
                incoming: Box::pin(incoming),
            })
        }
    }

    struct FakeAgent {
        from_client: UnboundedReceiver<Value>,
        to_client: UnboundedSender<String>,
        seen_methods: Vec<String>,
    }

    impl FakeAgent {
        fn new() -> (Self, Arc<FakeDialer>) {
            let (ctx, crx) = unbounded_channel();
            let (atx, arx) = unbounded_channel();
            (
                Self {
                    from_client: crx,
                    to_client: atx,
                    seen_methods: Vec::new(),
                },
                Arc::new(FakeDialer(Mutex::new(Some((ctx, arx))))),
            )
        }

        async fn next(&mut self) -> Value {
            let v = tokio::time::timeout(Duration::from_secs(5), self.from_client.recv())
                .await
                .expect("client message timeout")
                .expect("client channel open");
            if let Some(m) = v.get("method").and_then(Value::as_str) {
                self.seen_methods.push(m.to_owned());
            }
            v
        }

        fn respond(&self, id: &Value, result: impl serde::Serialize) {
            self.to_client
                .send(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
                .unwrap();
        }
    }

    fn connect_cfg(dialer: Arc<FakeDialer>) -> Connect {
        Connect {
            transport: Transport::Dial(dialer),
            cwd: PathBuf::from("/tmp"),
            resume: None,
            stderr_log: std::env::temp_dir().join("theuth-steer-native-test.log"),
            meta: None,
            model: None,
            effort: None,
            mcp_servers: Vec::new(),
        }
    }

    /// Fake-harness test: Native steering on a `_session/steering`-capable
    /// server sends `_session/steering` with the right params and does NOT send
    /// `session/cancel`.
    #[tokio::test]
    async fn native_steering_sends_extension_without_cancel() {
        let (mut fake, dialer) = FakeAgent::new();
        let (tx, _rx) = unbounded_channel();

        let connect_task = tokio::spawn(Harness::connect(connect_cfg(dialer), tx));

        // Handshake advertising `_meta.steering.supported = true` (codex-acp style)
        let init_req = fake.next().await;
        assert_eq!(init_req["method"], "initialize");
        let mut init = InitializeResponse::new(ProtocolVersion::V1);
        init.agent_info = Some(Implementation::new("@agentclientprotocol/codex-acp", "2.12.1"));
        init.meta = Some(meta_from(json!({ "steering": { "supported": true } })));
        fake.respond(&init_req["id"], init);

        let new_req = fake.next().await;
        assert_eq!(new_req["method"], "session/new");
        fake.respond(&new_req["id"], NewSessionResponse::new(SessionId::new("s1")));

        let harness = connect_task.await.unwrap().expect("connected");
        assert_eq!(harness.native_steer(), Some(NativeSteer::ExtensionMethod));

        // Start a running turn (kept open on the server side)
        let prompt_task = tokio::spawn(harness.prompt("start working".to_owned()));
        let prompt_req = fake.next().await;
        assert_eq!(prompt_req["method"], "session/prompt");

        // Send a native steer mid-turn
        let delivery = harness
            .steer("switch to plan B".to_owned())
            .expect("native steer supported");
        let SteerDelivery::Extension(steer_fut) = delivery else {
            panic!("expected Extension steer delivery");
        };
        let steer_task = tokio::spawn(steer_fut);

        let steer_req = fake.next().await;
        assert_eq!(steer_req["method"], STEER_EXTENSION_METHOD, "{steer_req}");
        assert_eq!(steer_req["params"]["sessionId"], "s1");
        assert_eq!(steer_req["params"]["prompt"][0]["text"], "switch to plan B");
        assert_eq!(
            steer_req["params"]["_meta"]["steering"]["idleBehavior"],
            "promptRequired"
        );
        fake.respond(&steer_req["id"], json!({ "outcome": "injected" }));

        let outcome = steer_task.await.unwrap().expect("steer ok");
        assert_eq!(outcome, SteerOutcome::Injected);

        // Complete the original turn and verify `session/cancel` was never sent
        fake.respond(&prompt_req["id"], PromptResponse::new(StopReason::EndTurn));
        let (stop, _) = prompt_task.await.unwrap().expect("turn ok");
        assert_eq!(stop, "end_turn");
        assert!(
            !fake.seen_methods.iter().any(|m| m == "session/cancel"),
            "native steering must NOT send session/cancel; saw: {:?}",
            fake.seen_methods
        );

        harness.close();
    }

    /// Fake-harness test: Antigravity CLI (`Antigravity ACP Server` 1.5.20)
    /// detects `AntigravityConcurrentPrompt`, steers via a second
    /// `session/prompt` without `session/cancel`, and normalises suffixed model
    /// ids before `session/set_config_option`.
    #[tokio::test]
    async fn antigravity_cli_concurrent_prompt_steer_and_model_normalisation() {
        let (mut fake, dialer) = FakeAgent::new();
        let (tx, _rx) = unbounded_channel();

        let connect_task = tokio::spawn(Harness::connect(connect_cfg(dialer), tx));

        let init_req = fake.next().await;
        assert_eq!(init_req["method"], "initialize");
        let mut init = InitializeResponse::new(ProtocolVersion::V1);
        init.agent_info = Some(Implementation::new("Antigravity ACP Server", "1.5.20"));
        fake.respond(&init_req["id"], init);

        let new_req = fake.next().await;
        assert_eq!(new_req["method"], "session/new");
        let model_opt = SessionConfigOption::new(
            SessionConfigId::new("model"),
            "Model",
            SessionConfigKind::Select(SessionConfigSelect::new(
                SessionConfigValueId::new("gemini-4-carbon"),
                SessionConfigSelectOptions::Ungrouped(vec![
                    SessionConfigSelectOption::new(
                        SessionConfigValueId::new("gemini-4-carbon"),
                        "Gemini 4 Carbon",
                    ),
                    SessionConfigSelectOption::new(
                        SessionConfigValueId::new("gemini-4-neon"),
                        "Gemini 4 Neon",
                    ),
                ]),
            )),
        )
        .category(SessionConfigOptionCategory::Model);
        let mut new_resp = NewSessionResponse::new(SessionId::new("agy-1"));
        new_resp.config_options = Some(vec![model_opt.clone()]);
        fake.respond(&new_req["id"], new_resp);

        let harness = connect_task.await.unwrap().expect("connected");
        assert_eq!(
            harness.native_steer(),
            Some(NativeSteer::AntigravityConcurrentPrompt)
        );

        // Verify model-id normalisation before `session/set_config_option`
        let h_clone = harness.clone();
        let set_task =
            tokio::spawn(async move { h_clone.set_config_option("model", "gemini-4-neon-high").await });
        let set_req = fake.next().await;
        assert_eq!(set_req["method"], "session/set_config_option");
        assert_eq!(set_req["params"]["configId"], "model");
        assert_eq!(
            set_req["params"]["value"], "gemini-4-neon",
            "must send base model id, never suffixed id"
        );
        fake.respond(&set_req["id"], json!({ "configOptions": [model_opt] }));
        set_task.await.unwrap().expect("set_config_option ok");

        // Verify concurrent `session/prompt` steering without `session/cancel`
        let first_task = tokio::spawn(harness.prompt("step 1".to_owned()));
        let first_req = fake.next().await;
        assert_eq!(first_req["method"], "session/prompt");

        let delivery = harness
            .steer("also check step 2".to_owned())
            .expect("agy native steer");
        let SteerDelivery::ConcurrentPrompt(second) = delivery else {
            panic!("expected ConcurrentPrompt steer delivery");
        };
        let second_task = tokio::spawn(second);
        let second_req = fake.next().await;
        assert_eq!(second_req["method"], "session/prompt");
        assert_eq!(
            second_req["params"]["prompt"][0]["text"],
            "also check step 2"
        );

        fake.respond(&first_req["id"], PromptResponse::new(StopReason::EndTurn));
        fake.respond(&second_req["id"], PromptResponse::new(StopReason::EndTurn));
        let _ = first_task.await.unwrap().expect("first ok");
        let _ = second_task.await.unwrap().expect("second ok");
        assert!(
            !fake.seen_methods.iter().any(|m| m == "session/cancel"),
            "must NOT send session/cancel; saw: {:?}",
            fake.seen_methods
        );

        harness.close();
    }

    /// Fake-harness test: `claude-agent-acp` advertising only
    /// `agentCapabilities._meta.claudeCode.promptQueueing: true` steers via a
    /// concurrent `session/prompt` without `session/cancel`; an unsupported
    /// harness returns `None` from `Harness::steer` (falling back to Interrupt).
    #[tokio::test]
    async fn claude_prompt_queueing_and_unsupported_fallback() {
        let (mut fake, dialer) = FakeAgent::new();
        let (tx, _rx) = unbounded_channel();
        let connect_task = tokio::spawn(Harness::connect(connect_cfg(dialer), tx));

        let init_req = fake.next().await;
        let mut init = InitializeResponse::new(ProtocolVersion::V1);
        init.agent_capabilities = AgentCapabilities::new()
            .meta(meta_from(json!({ "claudeCode": { "promptQueueing": true } })));
        fake.respond(&init_req["id"], init);

        let new_req = fake.next().await;
        fake.respond(&new_req["id"], NewSessionResponse::new(SessionId::new("c1")));

        let harness = connect_task.await.unwrap().expect("connected");
        assert_eq!(harness.native_steer(), Some(NativeSteer::ClaudePromptQueueing));

        let first_task = tokio::spawn(harness.prompt("work".to_owned()));
        let first_req = fake.next().await;
        let SteerDelivery::ConcurrentPrompt(second) =
            harness.steer("queued steer".to_owned()).expect("promptQueueing steer")
        else {
            panic!("expected ConcurrentPrompt");
        };
        let second_task = tokio::spawn(second);
        let second_req = fake.next().await;
        assert_eq!(second_req["method"], "session/prompt");
        assert_eq!(second_req["params"]["prompt"][0]["text"], "queued steer");

        fake.respond(&first_req["id"], PromptResponse::new(StopReason::EndTurn));
        fake.respond(&second_req["id"], PromptResponse::new(StopReason::EndTurn));
        let _ = first_task.await.unwrap().unwrap();
        let _ = second_task.await.unwrap().unwrap();
        assert!(!fake.seen_methods.iter().any(|m| m == "session/cancel"));
        harness.close();

        // Unsupported harness: native_steer() is None and steer() returns None
        let (mut fake2, dialer2) = FakeAgent::new();
        let (tx2, _rx2) = unbounded_channel();
        let connect2 = tokio::spawn(Harness::connect(connect_cfg(dialer2), tx2));
        let init2 = fake2.next().await;
        fake2.respond(&init2["id"], InitializeResponse::new(ProtocolVersion::V1));
        let new2 = fake2.next().await;
        fake2.respond(&new2["id"], NewSessionResponse::new(SessionId::new("u1")));
        let h2 = connect2.await.unwrap().expect("connected");
        assert_eq!(h2.native_steer(), None);
        assert!(h2.steer("nope".to_owned()).is_none());
        assert_eq!(
            resolve_effective(SteerMode::Native, h2.native_steer()),
            EffectiveSteer::Interrupt
        );
        h2.close();
    }
}
