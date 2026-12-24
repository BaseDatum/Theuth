//! The Monty path (40 §4.2–§4.3): one checkout per evaluation under the
//! sensor profile, `cwd` mounted read-only at `/cwd`, and a fixed five-entry
//! tool table answering the sandbox's calls.
//!
//! The table calls the tool structs directly — never the registry's `Invoke`
//! (40 §4.3): a sensor is read-only by construction, cannot wait on an
//! approval and must not raise one. Four of the five are `Risk::ReadOnly` on
//! the registry; `http_request` is `Mutating` there, and here the method/host
//! rule is its gate. Secret placeholders expand in `http_request` headers
//! only (37 §2), through the same `tools::secrets` hook the registry uses;
//! every result is scrubbed by the same redactor before it re-enters the
//! sandbox.
//!
//! `# mcp:` tools (40 §4.7) are the one exception: an MCP tool has no struct
//! here, so it goes through the registry — as [`AppInvoke`] without an
//! activation, which answers `NeedsApproval` instead of raising a card. A
//! listed tool must be registered, MCP and `read_only` at load ([`admit_mcp`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use kameo::actor::ActorRef;
use kameo::error::SendError;
use monty_types::{
    CallArgs, ExcType, MontyException, MontyObject, NameLookupResult, OsPolicy, ResourceLimits,
    SleepMode,
};
use runtime::SessionId;
use serde_json::Value;
use tokio::time::Instant;
use tools::{
    AppInvoke, AppInvoked, ErasedTool, InspectTool, McpAuth, McpServer, McpState, Risk,
    SessionResources, ToolCall, ToolCx, ToolOutput, ToolRegistry, ToolSource, ToolSpec,
};

use super::{Call, SensorError, SensorMeta, SensorProfile};
use crate::repl::{
    MontyPool as Pool, MountSpec, MountSpecMode, PoolError, ReplConfig, ResumeValue, TurnEvent,
    from_monty, on_print_sync, param_order, sanitize_ident, stubs, to_monty,
};

/// Left of the sensor's wall clock when an MCP call is given up, so the
/// reason is the server's, not a bare timeout (40 §4.7).
const MCP_MARGIN: Duration = Duration::from_millis(250);

/// One `# mcp:` tool admitted at load (40 §4.7).
#[derive(Clone, Debug)]
pub(super) struct McpBinding {
    /// The registry's spec; `risk` is already the effective one
    /// (`mcp/config.yaml` tool line → server line → annotations).
    spec: ToolSpec,
    /// The server offering it.
    server: String,
    /// [`tools::ToolInspection::identity`] every call is held to.
    identity: String,
    /// The Python name ([`sanitize_ident`]).
    ident: String,
    /// Positional parameter order, as the stub renders it.
    order: Vec<String>,
}

/// 40 §4.7's load gate: each `# mcp:` name is a registered MCP tool whose
/// effective risk is `read_only`. A mutating/destructive/off/unknown tool is
/// a header error; a tool missing because its server is down is `Unavailable`.
pub(super) async fn admit_mcp(
    registry: Option<&ActorRef<ToolRegistry>>,
    meta: &SensorMeta,
) -> Result<Vec<McpBinding>, SensorError> {
    let registry = registry.ok_or_else(|| {
        SensorError::Unavailable("sensor runtime: no tool registry for `# mcp:`".into())
    })?;
    let session = SessionId::new();
    let mut out = Vec::with_capacity(meta.mcp.len());
    for name in &meta.mcp {
        let inspected = registry
            .ask(InspectTool {
                session,
                name: name.clone(),
                args: None,
            })
            .await;
        let i = match inspected {
            Ok(i) => i,
            Err(SendError::HandlerError(_)) => return Err(missing(meta, name).await),
            Err(e) => {
                return Err(SensorError::Unavailable(format!(
                    "sensor runtime: tool registry: {e}"
                )));
            }
        };
        let ToolSource::Mcp { server, .. } = i.source else {
            return Err(SensorError::Header(format!(
                "{}: `# mcp: {name}`: not an MCP tool",
                meta.name
            )));
        };
        if i.spec.risk != Risk::ReadOnly {
            return Err(SensorError::Header(format!(
                "{}: mcp tool {name} is {}; sensors may only use read_only tools",
                meta.name,
                i.spec.risk.as_str()
            )));
        }
        out.push(McpBinding {
            ident: sanitize_ident(&i.spec.name),
            order: param_order(&i.spec.schema),
            spec: i.spec,
            server,
            identity: i.identity,
        });
    }
    Ok(out)
}

/// Why `name` is not registered: `off` on a running server, every server
/// that is down (it may be one of theirs), else unknown.
async fn missing(meta: &SensorMeta, name: &str) -> SensorError {
    let servers = servers().await.unwrap_or_default();
    let off = servers.iter().find(|s| {
        s.tools.iter().any(|t| {
            t.registered.is_none() && (t.name == name || format!("{}__{}", s.name, t.name) == name)
        })
    });
    if let Some(s) = off {
        return SensorError::Header(format!(
            "{}: mcp tool {name} is off on server {}",
            meta.name, s.name
        ));
    }
    let down: Vec<String> = servers.iter().filter_map(down).collect();
    if down.is_empty() {
        SensorError::Header(format!("{}: `# mcp: {name}`: no such MCP tool", meta.name))
    } else {
        SensorError::Unavailable(format!(
            "mcp tool {name} is not available: {}",
            down.join("; ")
        ))
    }
}

/// The MCP actor's server list; `None` without one.
async fn servers() -> Option<Vec<McpServer>> {
    let mcp = ActorRef::<tools::Mcp>::lookup(tools::MCP_ACTOR)
        .ok()
        .flatten()?;
    mcp.ask(tools::ListServers { session: None }).await.ok()
}

/// Why `s` cannot answer now (needs login, not connected); `None` when it
/// runs, or is deliberately not here (off, another engine).
fn down(s: &McpServer) -> Option<String> {
    if matches!(s.auth, McpAuth::Required) {
        return Some(format!(
            "mcp server {} needs login (`/login {}`)",
            s.name, s.name
        ));
    }
    match s.state {
        McpState::Connecting | McpState::Error | McpState::UnavailableHere => Some(format!(
            "mcp server {} is not connected{}",
            s.name,
            s.reason
                .as_deref()
                .map(|r| format!(": {r}"))
                .unwrap_or_default()
        )),
        _ => None,
    }
}

/// [`down`] for one server; gone from the list counts as down. `None`
/// without an MCP actor.
async fn server_down(server: &str) -> Option<String> {
    let servers = servers().await?;
    match servers.iter().find(|s| s.name == server) {
        Some(s) => down(s),
        None => Some(format!("mcp server {server} was removed")),
    }
}

/// The allowlist (40 §4.3) with each tool's positional parameter order: the
/// order [`stubs`] renders (required in schema order, then optional by name),
/// so `http_request(url, "GET", None, headers)` lands as the stub says.
const TABLE: [(&str, &[&str]); 5] = [
    ("http_request", &["url", "method", "body", "headers"]),
    (
        "read_file",
        &[
            "path", "limit", "numbers", "offset", "outline", "ranges", "tail",
        ],
    ),
    ("glob", &["pattern", "hidden", "limit", "path"]),
    ("list_dir", &["path"]),
    ("knowledge_search", &["query", "limit"]),
];

/// The five specs, for the `.pyi` the checker sees (40 §4.3: "stubs = the
/// allowlist only") — so a sensor author gets the signatures the model sees.
static SPECS: LazyLock<Vec<ToolSpec>> = LazyLock::new(|| {
    let hand = |name: &str, schema: Value, returns: &str, description: &str| ToolSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        schema,
        risk: Risk::ReadOnly,
        direct: false,
        returns: returns.to_owned(),
    };
    vec![
        hand(
            "http_request",
            serde_json::to_value(schemars::schema_for!(web::http::HttpRequestArgs))
                .unwrap_or_default(),
            "dict",
            "One HTTP request; GET anywhere, POST only to the sensor's `# hosts:`. Returns {url, status, headers, body, truncated, took_ms}.",
        ),
        tools::fs::ReadFile.spec(),
        tools::glob::Glob.spec(),
        tools::fs::ListDir.spec(),
        hand(
            "knowledge_search",
            serde_json::to_value(schemars::schema_for!(knowledge::tools::SearchArgs))
                .unwrap_or_default(),
            "list[dict]",
            "Search the knowledge base by keywords.",
        ),
    ]
});

/// The bridge's `http_request`, built once: 46 §5's bounds, its own client,
/// the local-network twin built; each call scopes it with the profile's
/// `allow_private_network`.
static HTTP: LazyLock<Result<web::http::HttpRequestTool, String>> = LazyLock::new(|| {
    web::fetch::Fetcher::new_with_timeouts(
        "theuth-sensor",
        web::http::MAX_BYTES,
        5,
        web::http::TIMEOUT,
        web::fetch::CONNECT_TIMEOUT,
    )
    .and_then(|f| f.with_private_network(true))
    .map(|f| web::http::HttpRequestTool {
        fetcher: Arc::new(f),
        deadline: web::http::TIMEOUT,
    })
    .map_err(|e| e.to_string())
});

/// What a sandbox future id is waiting on.
enum Target {
    /// A [`TABLE`] tool.
    Table(&'static str),
    /// `Bridge::mcp[i]`.
    Mcp(usize),
}

/// Why the drive loop stopped early: the pool, or an MCP server that cannot
/// answer (40 §4.7), which ends the evaluation as `Unavailable`.
enum Stop {
    Pool(PoolError),
    Sensor(SensorError),
}

impl From<PoolError> for Stop {
    fn from(e: PoolError) -> Self {
        Self::Pool(e)
    }
}

/// One evaluation's bridge state.
struct Bridge<'a> {
    meta: &'a SensorMeta,
    profile: &'a SensorProfile,
    cwd: PathBuf,
    data_dir: PathBuf,
    cx: ToolCx,
    /// Response bytes fetched so far, `http_request` and MCP (40 §5: ≤ 1 MiB per evaluation).
    fetched: usize,
    /// Sandbox future id → (tool, merged JSON args).
    pending: HashMap<u32, (Target, Value)>,
    /// The `# mcp:` tools admitted at load.
    mcp: &'a [McpBinding],
    /// Where they are called; `Some` whenever `mcp` is non-empty.
    registry: Option<ActorRef<ToolRegistry>>,
    /// MCP calls made, for unique call ids.
    mcp_calls: usize,
    /// The sensor's wall clock ends here.
    deadline: Instant,
    timeout: Duration,
}

/// Load the sensor, run `call.fn_name(...)` on a fresh checkout within
/// `call.timeout`, and return the decoded result value.
pub(super) async fn run(
    pool: &Arc<Pool>,
    profile: &SensorProfile,
    data_dir: &Path,
    call: &Call<'_>,
    mcp: &[McpBinding],
    registry: Option<ActorRef<ToolRegistry>>,
) -> Result<Value, SensorError> {
    let Call {
        meta,
        fn_name,
        state,
        args,
        cwd,
        timeout,
    } = *call;
    let src = std::fs::read_to_string(&meta.path)
        .map_err(|e| SensorError::Header(format!("{}: {e}", meta.name)))?;
    // `json.loads` of a repr'd literal: the checker learns nothing from
    // `inputs`, so the values travel inside the checked source.
    let args_json = serde_json::to_string(args).unwrap_or_else(|_| "{}".into());
    let call = match state {
        Some(s) => format!(
            "{fn_name}(_json.loads({}), _json.loads({}))",
            MontyObject::string(s.to_string()).py_repr(),
            MontyObject::string(args_json).py_repr()
        ),
        None => format!(
            "{fn_name}(_json.loads({}))",
            MontyObject::string(args_json).py_repr()
        ),
    };
    let code = format!("{src}\n\nimport json as _json\n_r = await {call}\n_r\n");
    let cwd = cwd.map_or_else(std::env::temp_dir, Path::to_path_buf);
    let cwd = std::fs::canonicalize(&cwd).unwrap_or(cwd);
    // 40 §4.7: the listed MCP tools join the allowlist's stubs.
    let specs: Vec<ToolSpec> = SPECS
        .iter()
        .cloned()
        .chain(mcp.iter().map(|b| b.spec.clone()))
        .collect();
    let cfg = ReplConfig {
        script_name: meta.name.clone(),
        limits: Some(ResourceLimits {
            max_memory: Some(profile.max_memory),
            max_suspensions: profile.max_suspensions,
            max_total_sleep: Some(profile.max_total_sleep),
            ..ResourceLimits::default()
        }),
        type_check: true,
        // The bridge raises `PermissionError` (40 §4.3); monty's trimmed
        // typeshed omits it, as it omits `open()` (see `repl::stubs`).
        type_check_stubs: Some(format!(
            "{}class PermissionError(Exception): ...\n",
            stubs(&specs)
        )),
        os_policy: OsPolicy {
            sleep: SleepMode::Zero,
            ..OsPolicy::default()
        },
        ..ReplConfig::default()
    };
    let mut mounts = match MountSpec::new("/cwd", &cwd, MountSpecMode::ReadOnly) {
        Ok(m) => vec![m],
        Err(e) => {
            tracing::warn!("sensor {}: mount /cwd → {}: {e}", meta.name, cwd.display());
            Vec::new()
        }
    };
    let netmon_dir = data_dir.join("netmon");
    if netmon_dir.is_dir() {
        match MountSpec::new("/netmon", &netmon_dir, MountSpecMode::ReadOnly) {
            Ok(m) => mounts.push(m),
            Err(e) => tracing::warn!(
                "sensor {}: mount /netmon → {}: {e}",
                meta.name,
                netmon_dir.display()
            ),
        }
    }
    let mut bridge = Bridge {
        meta,
        profile,
        cwd,
        data_dir: data_dir.to_path_buf(),
        cx: ToolCx {
            session: SessionId::new(),
            call_id: format!("sensor:{}", meta.name),
            quiet: true,
            resources: SessionResources::durable_arc(data_dir),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        },
        fetched: 0,
        pending: HashMap::new(),
        mcp,
        registry,
        mcp_calls: 0,
        deadline: Instant::now() + timeout,
        timeout,
    };
    let mut checkout = pool.checkout(&cfg).await.map_err(|e| pool_error(meta, e))?;
    let mut stdout = String::new();
    let mut on_print = on_print_sync(|_, t| stdout.push_str(t));
    // The pool's `request_timeout` is per pool, not per checkout; the
    // watcher's clock is enforced here. A checkout dropped mid-turn kills its
    // worker (monty-pool's `Drop`), so `while True: pass` dies with it.
    let drive = async {
        let mut ev = checkout
            .feed(code, Vec::new(), mounts, false, &mut on_print)
            .await?;
        loop {
            ev = match ev {
                TurnEvent::Complete(v) => return Ok::<_, Stop>(v),
                TurnEvent::NameLookup { name, .. } => {
                    let answer = if TABLE.iter().any(|(n, _)| *n == name)
                        || bridge.mcp.iter().any(|b| b.ident == name)
                    {
                        NameLookupResult::Value(MontyObject::function(name, None))
                    } else {
                        NameLookupResult::Undefined
                    };
                    checkout.resume_name_lookup(answer, &mut on_print).await?
                }
                TurnEvent::FunctionCall {
                    function_name,
                    args,
                    call_id,
                    ..
                } => {
                    let target = match TABLE.iter().find(|(n, _)| *n == function_name) {
                        Some((name, order)) => Some((Target::Table(name), merge(order, &args))),
                        None => bridge
                            .mcp
                            .iter()
                            .position(|b| b.ident == function_name)
                            .map(|i| (Target::Mcp(i), merge(&bridge.mcp[i].order, &args))),
                    };
                    let answer = match target {
                        Some(t) => {
                            bridge.pending.insert(call_id, t);
                            ResumeValue::Future
                        }
                        None => ResumeValue::NotFound,
                    };
                    checkout.resume(answer, &mut on_print).await?
                }
                TurnEvent::ResolveFutures {
                    pending_call_ids, ..
                } => {
                    // Sequential, so the fetched-bytes budget is exact.
                    let mut results = Vec::with_capacity(pending_call_ids.len());
                    for id in pending_call_ids {
                        let r = match bridge.pending.remove(&id) {
                            Some((Target::Table(name), args)) => bridge.call(name, args).await,
                            Some((Target::Mcp(i), args)) => {
                                bridge.mcp_call(i, args).await.map_err(Stop::Sensor)?
                            }
                            None => ResumeValue::Error(MontyException::new(
                                ExcType::RuntimeError,
                                Some("unknown pending call".into()),
                            )),
                        };
                        results.push((id, r));
                    }
                    checkout.resume_futures(results, &mut on_print).await?
                }
                // `max_total_sleep` is 0 and `SleepMode::Zero`: a sensor waits
                // through `next`, not `sleep` (40 §4.2).
                TurnEvent::OsCall {
                    system_sleep: Some(_),
                    ..
                } => {
                    checkout
                        .resume(ResumeValue::Return(MontyObject::none()), &mut on_print)
                        .await?
                }
                TurnEvent::OsCall { .. } => match checkout.resume_from_mounts(&mut on_print).await?
                {
                    Some(ev) => ev,
                    None => {
                        checkout
                            .resume(ResumeValue::NotHandled, &mut on_print)
                            .await?
                    }
                },
            };
        }
    };
    let out = match tokio::time::timeout(timeout, drive).await {
        Ok(Ok(v)) => Ok(from_monty(v.as_ref())),
        Ok(Err(Stop::Pool(e))) => Err(pool_error(meta, e)),
        Ok(Err(Stop::Sensor(e))) => Err(e),
        Err(_) => return Err(SensorError::Timeout(timeout)),
    };
    drop(on_print);
    if let Err(e) = checkout.finish().await {
        tracing::debug!("sensor {} checkout finish: {e}", meta.name);
    }
    if !stdout.is_empty() {
        tracing::info!(target: "sensor", "{} printed: {}", meta.name, stdout.trim_end());
    }
    out
}

/// A pool error as the gate's reason (40 §3.1). A typing failure naming an
/// undefined name is the allowlist refusing a tool at load (40 §4.3).
fn pool_error(meta: &SensorMeta, e: PoolError) -> SensorError {
    match e {
        PoolError::Typing(diag) => {
            // A tool name is snake_case; a capitalised name is a builtin the
            // checker does not know, reported as the diagnostic it is.
            let name = diag
                .split("Name `")
                .nth(1)
                .and_then(|s| s.split('`').next())
                .filter(|n| {
                    diag.contains("used when not defined")
                        && n.chars()
                            .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit())
                });
            match name {
                Some(n) => SensorError::Budget(format!("sensor uses {n}, not allowed")),
                None => SensorError::Failed(format!("{}: type check failed:\n{diag}", meta.name)),
            }
        }
        PoolError::Runtime(exc) if exc.exc_type() == ExcType::MemoryError => {
            SensorError::Budget(format!("heap: {exc}"))
        }
        PoolError::Runtime(exc) => {
            SensorError::Failed(tools::secrets::redact(&exc.to_string()).into_owned())
        }
        other => SensorError::Unavailable(format!("sensor runtime: {other}")),
    }
}

/// kwargs by name; positional args in `order`.
fn merge<S: AsRef<str>>(order: &[S], args: &CallArgs) -> Value {
    let mut out = serde_json::Map::new();
    for (i, a) in args.args().enumerate() {
        if let Some(k) = order.get(i) {
            out.insert(k.as_ref().to_owned(), from_monty(a));
        }
    }
    for (k, v) in args.kwargs() {
        if let Some(k) = k.as_str() {
            out.insert(k.to_owned(), from_monty(v));
        }
    }
    Value::Object(out)
}

fn deny(msg: impl Into<String>) -> ResumeValue {
    ResumeValue::Error(MontyException::new(
        ExcType::PermissionError,
        Some(msg.into()),
    ))
}

/// 40 §4.3's method rule: `GET` anywhere, `POST` only to a declared host.
pub(super) fn host_rule(method: &str, url: &str, hosts: &[String]) -> Result<(), String> {
    match method.trim().to_ascii_uppercase().as_str() {
        "GET" => Ok(()),
        "POST" => {
            let host = url::Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
                .ok_or_else(|| format!("http_request: no host in `{url}`"))?;
            if hosts.contains(&host) {
                Ok(())
            } else {
                Err(format!(
                    "http_request: POST to {host} is not allowed; declare it in `# hosts:`"
                ))
            }
        }
        other => Err(format!(
            "http_request: method {other} is not allowed in a sensor (GET, or POST to `# hosts:`)"
        )),
    }
}

impl Bridge<'_> {
    /// One `# mcp:` call (40 §4.7) through the registry as an app call
    /// without an activation: whatever the policy would ask for is refused
    /// (`NeedsApproval`), never raised. Secret placeholders are refused
    /// before the registry sees them (they would raise the policy to ask).
    /// `Err` ends the evaluation: the server cannot answer.
    async fn mcp_call(&mut self, i: usize, args: Value) -> Result<ResumeValue, SensorError> {
        let all = self.mcp;
        let b = &all[i];
        let name = b.spec.name.as_str();
        if tools::secrets::mentions(&args) {
            return Ok(deny(format!(
                "{name}: secret placeholders are not allowed in MCP arguments from a sensor"
            )));
        }
        let Some(registry) = &self.registry else {
            return Err(SensorError::Unavailable(
                "sensor runtime: no tool registry for `# mcp:`".into(),
            ));
        };
        self.mcp_calls += 1;
        let invoke = AppInvoke {
            call: ToolCall {
                id: format!("{}:mcp{}", self.cx.call_id, self.mcp_calls),
                name: name.to_owned(),
                args,
                session: self.cx.session,
                quiet: true,
            },
            activation: None,
            expected_identity: b.identity.clone(),
        };
        let left = self
            .deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(MCP_MARGIN);
        let invoked = match tokio::time::timeout(left, registry.ask(invoke)).await {
            Ok(Ok(invoked)) => invoked,
            Ok(Err(e)) => {
                return Err(SensorError::Unavailable(format!(
                    "mcp tool {name}: tool registry: {e}"
                )));
            }
            Err(_) => {
                return Err(SensorError::Unavailable(format!(
                    "mcp tool {name}: server {} did not answer within the sensor's {}s timeout",
                    b.server,
                    self.timeout.as_secs()
                )));
            }
        };
        let mut out = match invoked {
            AppInvoked::Completed(out) => {
                if out.is_error
                    && let Some(why) = server_down(&b.server).await
                {
                    return Err(SensorError::Unavailable(why));
                }
                out
            }
            AppInvoked::NeedsApproval => {
                return Ok(deny(format!(
                    "{name}: the tool policy asks for approval; a sensor never raises one"
                )));
            }
            // Pruned since load: its server disconnected (or was removed).
            AppInvoked::Unavailable(why) if why.starts_with("unknown tool") => {
                return Err(SensorError::Unavailable(
                    server_down(&b.server).await.unwrap_or_else(|| {
                        format!(
                            "mcp tool {name} is unavailable: server {} is not connected",
                            b.server
                        )
                    }),
                ));
            }
            AppInvoked::Unavailable(why) => {
                return Ok(deny(tools::secrets::redact(&why).into_owned()));
            }
        };
        self.fetched +=
            out.content.len() + out.structured.as_ref().map_or(0, |v| v.to_string().len());
        if self.fetched > self.profile.max_fetch_bytes {
            out = ToolOutput::err(format!(
                "over budget: {} bytes fetched this evaluation (limit {})",
                self.fetched, self.profile.max_fetch_bytes
            ));
        }
        Ok(result(name, out))
    }

    /// Run one allowlisted call and turn its output into the sandbox's value
    /// or exception (the shape `repl::tool_result` gives a cell).
    async fn call(&mut self, name: &'static str, mut args: Value) -> ResumeValue {
        let out = match name {
            "http_request" => match self.http(&mut args).await {
                Ok(out) => out,
                Err(e) => return deny(e),
            },
            "knowledge_search" => self.knowledge(args).await,
            _ => match self.rooted(name, &mut args) {
                Ok(()) => {
                    let tool: &dyn ErasedTool = match name {
                        "read_file" => &tools::fs::ReadFile,
                        "glob" => &tools::glob::Glob,
                        _ => &tools::fs::ListDir,
                    };
                    tool.call(args, self.cx.clone())
                        .await
                        .unwrap_or_else(|e| ToolOutput::err(e.to_string()))
                }
                Err(e) => return deny(e),
            },
        };
        result(name, out)
    }

    /// The method/host rule, header-only secret expansion (37 §2), the
    /// fetched-bytes budget (40 §5).
    async fn http(&mut self, args: &mut Value) -> Result<ToolOutput, String> {
        let method = args["method"].as_str().unwrap_or("").to_owned();
        let url = args["url"].as_str().unwrap_or("").to_owned();
        host_rule(&method, &url, &self.meta.hosts)?;
        if tools::secrets::mentions(&args["url"]) || tools::secrets::mentions(&args["body"]) {
            return Err(
                "http_request: secret placeholders are allowed in headers only (37 §2)".into(),
            );
        }
        if let Some(h) = args.get_mut("headers").filter(|h| !h.is_null()) {
            tools::secrets::expand(h).map_err(|e| format!("http_request: {e}"))?;
        }
        let tool = HTTP.as_ref().map_err(|e| format!("http client: {e}"))?;
        let mut out = tools::egress::scope(
            self.profile.allow_private_network,
            ErasedTool::call(tool, args.take(), self.cx.clone()),
        )
        .await
        .unwrap_or_else(|e| ToolOutput::err(e.to_string()));
        let body = out
            .structured
            .as_ref()
            .and_then(|s| s.get("body"))
            .map_or(0, |b| match b {
                Value::String(s) => s.len(),
                Value::Null => 0,
                other => other.to_string().len(),
            });
        self.fetched += body;
        if self.fetched > self.profile.max_fetch_bytes {
            out = ToolOutput::err(format!(
                "over budget: {} bytes fetched this evaluation (limit {})",
                self.fetched, self.profile.max_fetch_bytes
            ));
        }
        Ok(out)
    }

    /// `knowledge_search` through the knowledge actor's store handle; the
    /// bundle is read, nothing written.
    async fn knowledge(&self, args: Value) -> ToolOutput {
        let Ok(Some(actor)) =
            ActorRef::<knowledge::KnowledgeActor>::lookup(knowledge::KNOWLEDGE_ACTOR)
        else {
            return ToolOutput::err("knowledge_search: knowledge is not running");
        };
        let Ok(k) = actor.ask(knowledge::Handle).await else {
            return ToolOutput::err("knowledge_search: knowledge is not running");
        };
        ErasedTool::call(&knowledge::tools::SearchTool(k), args, self.cx.clone())
            .await
            .unwrap_or_else(|e| ToolOutput::err(e.to_string()))
    }

    /// Root `path` at `cwd` (40 §4.3) or read-only `/netmon` (`<data_dir>/netmon`, 251 Part C D2-5):
    /// relative paths join `cwd`, `/cwd/...` is the mount's spelling of the same, `/netmon/...` maps
    /// read-only into `<data_dir>/netmon`, and anything resolving outside its root is refused.
    fn rooted(&self, name: &str, args: &mut Value) -> Result<(), String> {
        let given = match args.get("path") {
            None | Some(Value::Null) => {
                args["path"] = Value::String(self.cwd.display().to_string());
                return Ok(());
            }
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err(format!("{name}: path must be a string")),
        };
        if let Ok(rel) = Path::new(&given).strip_prefix("/netmon") {
            let root_raw = self.data_dir.join("netmon");
            let root = std::fs::canonicalize(&root_raw)
                .map_err(|e| format!("{name}: {given}: {e}"))?;
            let joined = if rel.as_os_str().is_empty() {
                root.clone()
            } else {
                root.join(rel)
            };
            let real =
                std::fs::canonicalize(&joined).map_err(|e| format!("{name}: {given}: {e}"))?;
            if !real.starts_with(&root) {
                return Err(format!("{name}: {given} is outside /netmon"));
            }
            args["path"] = Value::String(real.display().to_string());
            return Ok(());
        }
        let rel = Path::new(&given)
            .strip_prefix("/cwd")
            .map_or(Path::new(&given), |p| p);
        let joined = self.cwd.join(rel);
        let real = std::fs::canonicalize(&joined).map_err(|e| format!("{name}: {given}: {e}"))?;
        if !real.starts_with(&self.cwd) {
            return Err(format!("{name}: {given} is outside cwd"));
        }
        args["path"] = Value::String(real.display().to_string());
        Ok(())
    }
}

/// Tool output → sandbox return value or exception, redacted (37 §3.4).
fn result(name: &str, mut out: ToolOutput) -> ResumeValue {
    tools::secrets::redact_output(&mut out);
    if out.is_error {
        let msg = if out.content.starts_with(name) {
            out.content
        } else {
            format!("{name}: {}", out.content)
        };
        return ResumeValue::Error(MontyException::new(ExcType::RuntimeError, Some(msg)));
    }
    let value = match out.structured {
        Some(v) => to_monty(&v),
        None => match serde_json::from_str::<Value>(&out.content) {
            Ok(v @ (Value::Object(_) | Value::Array(_))) => to_monty(&v),
            _ => MontyObject::string(out.content),
        },
    };
    ResumeValue::Return(value)
}
