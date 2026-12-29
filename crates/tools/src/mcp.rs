//! MCP client: every `*.json` in `<data_dir>/mcp/` holds one or more servers in
//! whatever layout its README used; each remote tool registers under its own
//! name (no prefix). The directory is watched and reconciled on change;
//! `<data_dir>/mcp/config.yaml` overrides a tool's [`Risk`] per server or per
//! tool, or turns it `off` (design docs 01 §1.4, 12 §5). A tool's default risk
//! comes from its `ToolAnnotations`. `<data_dir>/mcp/repos/` holds git clones
//! of server sources; an entry's `cwd` resolves against the mcp dir (design
//! doc 04 §3). `<data_dir>/mcp/homes.yaml` names each server's home engine:
//! the directory replicates to every mesh engine, but a server runs only at
//! home unless it runs everywhere; a failed start backs off (design doc 187).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::future::BoxFuture;
use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use kameo::reply::{DelegatedReply, ReplySender};
#[cfg(not(target_os = "ios"))]
use notify::Watcher;
use rmcp::model::{CallToolRequestParams, ContentBlock, ProtocolVersion};
#[cfg(not(target_os = "ios"))]
use rmcp::service::ServiceExt;
use rmcp::service::{
    ClientInitializeError, ClientLifecycleMode, ClientServiceExt, RoleClient, RunningService,
};
use rmcp::transport::StreamableHttpClientTransport;
#[cfg(not(target_os = "ios"))]
use rmcp::transport::TokioChildProcess;
use rmcp::transport::auth::{AuthClient, AuthorizationRequest, AuthorizationSession};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use runtime::Runtime;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::registry::{
    AttachMcp, HiddenTools, NonMcpToolNames, PruneMcpTools, RegisterTool, ToolRegistry,
    UnregisterMcpServer,
};
use crate::{
    DynTool, ErasedTool, Gate, MCP_ACTOR, McpEntry, Policy, PolicyAction, Risk, ToolCx, ToolOutput,
    ToolSource, ToolSpec, git, images, secrets,
};

pub mod apps;
mod client;
pub mod media;
mod oauth;
pub mod provenance;
mod tools;

/// A server that has not finished its lifecycle (`server/discover`, or the
/// legacy `initialize` after rmcp's 10 s discover probe) + `tools/list` by then
/// is dropped and recorded as a connect error; the next reconcile retries it.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// 187: the first retry after a failed start; it doubles per failure up to [`RETRY_CAP`].
const RETRY_FIRST: Duration = Duration::from_secs(30);
const RETRY_CAP: Duration = Duration::from_secs(30 * 60);
/// 187: the theuth-owned sidecar naming each server's home (replicates with the directory).
const HOMES: &str = "homes.yaml";

/// How to reach a server; the normalised form of one file entry.
#[derive(Clone, Debug, PartialEq)]
enum Transport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        /// Absolute; relative `cwd` in the file was joined onto the mcp dir.
        cwd: Option<PathBuf>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
        /// Pre-registered OAuth client, for servers offering neither DCR nor CIMD.
        oauth: Option<OauthClient>,
        /// Optional per-server override for `web.allow_private_network` on OAuth
        /// discovery, registration, token exchange, and token refresh.
        allow_private_network: Option<bool>,
    },
}

/// The entry's optional `oauth` object (design doc 05 §3.2). Every field is
/// optional: `client_id` (+ `client_secret`) for servers offering neither DCR
/// nor CIMD, `scopes`, and `redirect_uri` for servers that only accept a
/// registered loopback URL (`http://localhost:8765/callback`).
#[derive(Clone, Debug, Default, PartialEq)]
struct OauthClient {
    client_id: Option<String>,
    client_secret: Option<String>,
    scopes: Vec<String>,
    redirect_uri: Option<String>,
}

impl OauthClient {
    /// Expand every OAuth config string (`client_id`, `client_secret`, `scopes`,
    /// `redirect_uri`) through [`expand`] at login time.
    async fn expand(&self) -> anyhow::Result<Self> {
        let client_id = match &self.client_id {
            Some(v) => Some(expand(v).await?),
            None => None,
        };
        let client_secret = match &self.client_secret {
            Some(v) => Some(expand(v).await?),
            None => None,
        };
        let mut scopes = Vec::with_capacity(self.scopes.len());
        for s in &self.scopes {
            scopes.push(expand(s).await?);
        }
        let redirect_uri = match &self.redirect_uri {
            Some(v) => Some(expand(v).await?),
            None => None,
        };
        Ok(Self {
            client_id,
            client_secret,
            scopes,
            redirect_uri,
        })
    }

    /// Loopback port to listen on and the redirect URI to register: the
    /// configured one, else an ephemeral `http://127.0.0.1:<port>/callback`.
    fn redirect(&self) -> Result<(u16, Option<String>), String> {
        let Some(uri) = &self.redirect_uri else {
            return Ok((0, None));
        };
        let parsed = reqwest::Url::parse(uri).map_err(|e| format!("oauth.redirect_uri: {e}"))?;
        let port = parsed
            .port_or_known_default()
            .ok_or_else(|| format!("oauth.redirect_uri `{uri}` has no port"))?;
        Ok((port, Some(uri.clone())))
    }
}

/// One desired server. Equality is what "changed" means for reconcile.
#[derive(Clone, Debug, PartialEq)]
struct ServerSpec {
    transport: Transport,
    /// Optional per-server base `tools/call` timeout from MCP JSON
    /// (`timeout_secs` or `timeout`). When unset, calls without progress time
    /// out after 2 min and calls that report progress reset a 10 min timer.
    timeout: Option<Duration>,
}

impl ServerSpec {
    fn cwd(&self) -> Option<&Path> {
        match &self.transport {
            Transport::Stdio { cwd, .. } => cwd.as_deref(),
            Transport::Http { .. } => None,
        }
    }

    /// The entry as an app may inspect it (46 §3.2): scrubbed per
    /// [`McpEntry`], display only. `repo` is the clone under `<dir>/repos/`
    /// holding `cwd`, when any.
    fn entry(&self, dir: &Path) -> McpEntry {
        match &self.transport {
            Transport::Stdio {
                command,
                args,
                env,
                cwd,
            } => McpEntry::Stdio {
                command: secrets::redact(command).into_owned(),
                args: scrub_argv(args),
                cwd: cwd.clone(),
                env: env.keys().cloned().collect(),
                repo: repo_of(dir, self),
            },
            Transport::Http { url, .. } => McpEntry::Http {
                url: scrub_url(url),
            },
        }
    }

    /// [`ErasedTool::origin`] for every tool of `server`: sha256 hex of the
    /// *raw* entry (unexpanded command/args/env/cwd, or URL with query and
    /// headers), so a changed endpoint parameter, argv or credential is a
    /// different identity while nothing of the entry leaves this hash.
    fn origin(&self, server: &str) -> String {
        let raw = match &self.transport {
            Transport::Stdio {
                command,
                args,
                env,
                cwd,
            } => serde_json::json!({
                "server": server, "command": command, "args": args, "env": env, "cwd": cwd,
            }),
            Transport::Http { url, headers, .. } => serde_json::json!({
                "server": server, "url": url, "headers": headers,
            }),
        };
        format!("mcp:{}", platform::sha256::hex(raw.to_string().as_bytes()))
    }
}

/// Flag names whose following value (or `=value`) is a credential.
fn credential_flag(flag: &str) -> bool {
    let name = flag.trim_start_matches('-').to_ascii_lowercase();
    name == "p"
        || [
            "token",
            "secret",
            "pass",
            "key",
            "auth",
            "credential",
            "bearer",
        ]
        .iter()
        .any(|w| name.contains(w))
}

/// Argv for display and hashing: vault values → placeholders; the value of
/// a credential-looking flag → `<redacted>`, whether `--flag value` or
/// `--flag=value`. `${VAR}` references stay: they are names, not values.
/// ponytail: name heuristic for literal secrets no vault knows; the vault is
/// the real answer (37), this only keeps an obvious `--token abc` off screen.
fn scrub_argv(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut mask_next = false;
    for a in args {
        if mask_next {
            out.push("<redacted>".to_owned());
            mask_next = false;
            continue;
        }
        if a.starts_with('-') {
            match a.split_once('=') {
                Some((flag, _)) if credential_flag(flag) => {
                    out.push(format!("{flag}=<redacted>"));
                    continue;
                }
                None if credential_flag(a) => mask_next = true,
                _ => {}
            }
        }
        out.push(secrets::redact(a).into_owned());
    }
    out
}

/// Scheme, host, port and path only: no userinfo, query or fragment, where
/// tokens travel. Unparsable stays as the vault-redacted text.
fn scrub_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            u.to_string()
        }
        Err(_) => secrets::redact(url).into_owned(),
    }
}

fn is_entry(v: &Value) -> bool {
    v.get("command").is_some() || v.get("url").is_some()
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn string_map(v: Option<&Value>) -> BTreeMap<String, String> {
    v.and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_timeout(v: &Value) -> Option<Duration> {
    let raw = v.get("timeout_secs").or_else(|| v.get("timeout"))?;
    let secs = raw.as_f64()?;
    if !secs.is_finite() || secs <= 0.0 {
        tracing::warn!(timeout = %raw, "mcp entry: timeout must be a positive number of seconds");
        return None;
    }
    // Cap at 24h so a typo cannot overflow Duration::from_secs_f64.
    Some(Duration::from_secs_f64(secs.min(86_400.0)))
}

/// Normalise one entry; `None` for disabled or malformed. `dir` anchors a
/// relative `cwd` (`Path::join` keeps an absolute one as is).
fn entry(v: &Value, dir: &Path) -> Option<ServerSpec> {
    if v.get("enabled") == Some(&Value::Bool(false))
        || v.get("disabled") == Some(&Value::Bool(true))
    {
        return None;
    }
    let timeout = parse_timeout(v);
    if let Some(url) = v.get("url").and_then(Value::as_str) {
        // `type` (http/sse/remote/streamable-http) is not consulted: everything is streamable HTTP.
        let str_of = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
        let oauth = v
            .get("oauth")
            .filter(|o| o.is_object())
            .map(|o| OauthClient {
                client_id: str_of(o, "client_id"),
                client_secret: str_of(o, "client_secret"),
                scopes: strings(o.get("scopes")),
                redirect_uri: str_of(o, "redirect_uri"),
            });
        return Some(ServerSpec {
            transport: Transport::Http {
                url: url.to_owned(),
                headers: string_map(v.get("headers")),
                oauth,
                allow_private_network: v.get("allow_private_network").and_then(Value::as_bool),
            },
            timeout,
        });
    }
    let env = string_map(v.get("env").or_else(|| v.get("environment")));
    let (command, args) = match v.get("command")? {
        Value::String(c) => (c.clone(), strings(v.get("args"))),
        Value::Array(a) => {
            let mut parts = a.iter().filter_map(Value::as_str).map(str::to_owned);
            let exe = parts.next()?;
            let mut args: Vec<String> = parts.collect();
            args.extend(strings(v.get("args")));
            (exe, args)
        }
        other => {
            tracing::warn!(command = %other, "mcp entry: `command` must be a string or array");
            return None;
        }
    };
    let cwd = v.get("cwd").and_then(Value::as_str).map(|c| dir.join(c));
    Some(ServerSpec {
        transport: Transport::Stdio {
            command,
            args,
            env,
            cwd,
        },
        timeout,
    })
}

/// Structural detection: an entry is any object with `command` or `url`. Root
/// entry → one server named `stem`; else top-level entries and one wrapper
/// level (`mcpServers`, `mcp`, `servers`, …).
fn parse_file(stem: &str, json: &Value, dir: &Path) -> Vec<(String, ServerSpec)> {
    if is_entry(json) {
        return entry(json, dir)
            .map(|s| vec![(stem.to_owned(), s)])
            .unwrap_or_default();
    }
    let Some(root) = json.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (k, v) in root {
        if is_entry(v) {
            out.extend(entry(v, dir).map(|s| (k.clone(), s)));
        } else if let Some(wrapper) = v.as_object() {
            for (k2, v2) in wrapper {
                if is_entry(v2) {
                    out.extend(entry(v2, dir).map(|s| (k2.clone(), s)));
                }
            }
        }
    }
    out
}

/// What [`remove_entry`] decided for the file.
#[derive(Debug, PartialEq)]
enum FileEdit {
    /// The file held only `name` as a bare entry: delete it.
    Delete,
    /// `"disabled": true` was set on `name`'s entry: rewrite the file.
    Rewrite,
}

/// Drop server `name` from a file's JSON, mirroring [`parse_file`]'s shapes;
/// `None` when the file does not hold it.
fn remove_entry(json: &mut Value, stem: &str, name: &str) -> Option<FileEdit> {
    if is_entry(json) {
        return (stem == name).then_some(FileEdit::Delete);
    }
    let root = json.as_object_mut()?;
    let target = if root.get(name).is_some_and(is_entry) {
        root.get_mut(name)
    } else {
        root.values_mut()
            .filter_map(Value::as_object_mut)
            .find_map(|w| w.get_mut(name).filter(|v| is_entry(v)))
    };
    target?
        .as_object_mut()?
        .insert("disabled".to_owned(), Value::Bool(true));
    Some(FileEdit::Rewrite)
}

/// `<data_dir>/mcp/config.yaml`: per-server and per-tool [`Gate`] lines, a
/// [`Risk`] override or `off` (12 §5). Machine-written by [`SetGate`]
/// (comments are not preserved); `BTreeMap` keeps the output stable.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Gates {
    servers: BTreeMap<String, ServerGate>,
}

/// `deny_unknown_fields` so a pre-12 §5 `gate: allow` line fails loudly
/// instead of being ignored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ServerGate {
    /// Every tool of the server; `None` = each tool's annotations.
    #[serde(skip_serializing_if = "Option::is_none")]
    risk: Option<Gate>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    tools: BTreeMap<String, Gate>,
    /// Optional suggested tool profile offered to the owner on load (never applied silently).
    /// Stored as raw YAML value so one malformed `suggested_profile` cannot fail parsing of
    /// `mcp/config.yaml` and wipe risk gates for every other server; validated per server in
    /// [`sync_mcp_suggested_profiles`].
    #[serde(skip_serializing_if = "Option::is_none")]
    suggested_profile: Option<serde_yaml::Value>,
}

impl Gates {
    /// The server line; `None` = annotations.
    fn for_server(&self, server: &str) -> Option<Gate> {
        self.servers.get(server).and_then(|g| g.risk)
    }

    /// `Some(Off)` on the server line: not connected.
    fn server_off(&self, server: &str) -> bool {
        self.for_server(server) == Some(Gate::Off)
    }

    /// tool line → server line → `None` (annotations).
    fn for_tool(&self, server: &str, tool: &str) -> Option<Gate> {
        self.servers
            .get(server)
            .and_then(|g| g.tools.get(tool).copied().or(g.risk))
    }

    /// The tool's own line, ignoring inheritance.
    fn own(&self, server: &str, tool: &str) -> Option<Gate> {
        self.servers.get(server)?.tools.get(tool).copied()
    }

    /// Set or clear (`None`) a server or tool line; an emptied server entry is dropped.
    fn set(&mut self, server: &str, tool: Option<&str>, gate: Option<Gate>) {
        let g = self.servers.entry(server.to_owned()).or_default();
        match (tool, gate) {
            (None, a) => g.risk = a,
            (Some(t), Some(a)) => {
                g.tools.insert(t.to_owned(), a);
            }
            (Some(t), None) => {
                g.tools.remove(t);
            }
        }
        if g.risk.is_none() && g.tools.is_empty() && g.suggested_profile.is_none() {
            self.servers.remove(server);
        }
    }
}

/// 216 §8: the server-key prefix reserved for external plugins' tools in `config.yaml`
/// (`plugin.turns: {risk: off}`) and in session hides. No MCP server may be named with it.
pub const PLUGIN_SERVER_PREFIX: &str = "plugin.";

/// 216 §8: the reserved server key of plugin `name`'s tools (`plugin.<name>`).
pub fn plugin_server_key(name: &str) -> String {
    format!("{PLUGIN_SERVER_PREFIX}{name}")
}

/// 216 §8: the gate line of `<mcp_dir>/config.yaml` for `tool` of `server` (tool line, else
/// server line), `None` when neither names one: the caller falls back to annotations, the same
/// order as an MCP tool's risk. A plugin's server is [`plugin_server_key`].
pub fn gate_for(mcp_dir: &Path, server: &str, tool: &str) -> Option<Gate> {
    load_gates(&mcp_dir.join("config.yaml")).for_tool(server, tool)
}

/// Missing file = annotations; unreadable/unparsable = warn + annotations.
fn load_gates(path: &Path) -> Gates {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Gates::default(),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "mcp gates unreadable");
            return Gates::default();
        }
    };
    match serde_yaml::from_str::<Option<Gates>>(&text) {
        Ok(g) => g.unwrap_or_default(),
        Err(e) => {
            tracing::warn!(
                path = %path.display(), error = %e,
                "mcp gates invalid (values are read_only | mutating | destructive | off), all default"
            );
            Gates::default()
        }
    }
}

/// 187: `<data_dir>/mcp/homes.yaml`, keyed by server name so every file shape
/// works and third-party files stay untouched. Machine-written; replicates
/// with the directory (one row, last writer wins: a lost claim is made again
/// by the next reconcile of the engine it belongs to).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Homes {
    servers: BTreeMap<String, Home>,
}

/// One server's line in [`Homes`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Home {
    /// Mesh engine id of the home; `None` until an engine claims it.
    #[serde(skip_serializing_if = "Option::is_none")]
    engine: Option<String>,
    /// The home's name when it was stamped; display only.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// Run on every engine, not only at home.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    everywhere: bool,
    /// Engines it is turned off on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    off: Vec<String>,
}

impl Homes {
    fn engine(&self, server: &str) -> Option<&str> {
        self.servers.get(server)?.engine.as_deref()
    }
}

/// Missing = no homes. Unreadable or unparsable is an error: the caller keeps
/// what it had and writes nothing, so a typo never drops homes mesh-wide.
fn load_homes(dir: &Path) -> Result<Homes, String> {
    let path = dir.join(HOMES);
    match std::fs::read_to_string(&path) {
        Ok(t) => serde_yaml::from_str::<Option<Homes>>(&t)
            .map(Option::unwrap_or_default)
            .map_err(|e| format!("{} is invalid: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Homes::default()),
        Err(e) => Err(format!("{} is unreadable: {e}", path.display())),
    }
}

/// Dotfile temp then rename: the watcher and the mirror never read a half file.
fn write_homes(dir: &Path, homes: &Homes) -> Result<(), String> {
    let text = serde_yaml::to_string(homes).map_err(|e| e.to_string())?;
    let path = dir.join(HOMES);
    platform::files::write_atomic(&path, text.as_bytes())
        .map_err(|e| format!("write {}: {e}", path.display()))
}

/// 187: this engine as the mesh names it — the id a [`Home`] holds, and the
/// name shown for it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Machine {
    /// Mesh engine id.
    id: String,
    /// Display name (`mesh.name`, else the hostname).
    name: String,
}

static MACHINE: parking_lot::RwLock<Option<Machine>> = parking_lot::RwLock::new(None);

/// 187: name this engine for MCP homes. `t` calls it before the plugins start
/// (from the stored mesh identity), the mesh plugin at start and on a rename.
/// Never called (no mesh): every server runs here and none is claimed.
pub fn set_machine(id: &str, name: &str) {
    let m = Machine {
        id: id.to_owned(),
        name: name.to_owned(),
    };
    *MACHINE.write() = Some(m.clone());
    if let Ok(Some(mcp)) = ActorRef::<Mcp>::lookup(MCP_ACTOR)
        && let Ok(rt) = tokio::runtime::Handle::try_current()
    {
        rt.spawn(async move {
            let _ = mcp.tell(SetMachine(m)).await;
        });
    }
}

fn machine() -> Option<Machine> {
    MACHINE.read().clone()
}

/// This engine's paired peers (mesh ids, `mesh` `Net::paired_ids`); `None` = unknown (no endpoint yet).
type Paired = fn() -> Option<Vec<String>>;

static PAIRED: std::sync::OnceLock<Paired> = std::sync::OnceLock::new();

/// 187: the mesh plugin hands over its paired set at start, so a server whose
/// home is not paired here runs on one engine still in the mesh.
pub fn set_paired_check(f: Paired) {
    let _ = PAIRED.set(f);
}

fn paired() -> Option<Vec<String>> {
    PAIRED.get().and_then(|f| f())
}

/// 187: the mesh plugin calls this when the paired set changed: homes on an
/// engine that left (or came back) are placed again.
pub fn peers_changed() {
    if let Ok(Some(mcp)) = ActorRef::<Mcp>::lookup(MCP_ACTOR)
        && let Ok(rt) = tokio::runtime::Handle::try_current()
    {
        rt.spawn(async move {
            let _ = mcp.tell(Reconcile).await;
        });
    }
}

/// Where a wanted server stands on this engine, before any connect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Here,
    /// Its home is not paired here (it left, or a peer row not applied yet)
    /// and this engine is the lowest id among itself and its peers: it runs
    /// here, written nowhere, so a re-pair gives it back.
    Adopted,
    /// Its home is another engine (or nobody claimed it yet) and it does not run everywhere.
    Elsewhere,
    /// Turned off on this engine.
    OffHere,
}

impl Place {
    fn runs(self) -> bool {
        matches!(self, Place::Here | Place::Adopted)
    }
}

/// No machine (no mesh) = here: a lone engine runs everything. `peers` is
/// this engine's paired set (`None` = unknown: a home is then never adopted).
fn place(home: Option<&Home>, me: Option<&Machine>, peers: Option<&[String]>) -> Place {
    let Some(me) = me else {
        return Place::Here;
    };
    match home {
        Some(h) if h.off.contains(&me.id) => Place::OffHere,
        Some(h) if h.everywhere || h.engine.as_deref() == Some(me.id.as_str()) => Place::Here,
        Some(Home {
            engine: Some(e), ..
        }) if peers.is_some_and(|p| !p.contains(e) && p.iter().all(|p| me.id < *p)) => {
            Place::Adopted
        }
        _ => Place::Elsewhere,
    }
}

/// 187: may this engine claim a server without a home? `writer` is its
/// file's replica row: `None` = no row, so the file appeared here (a peer's
/// file is a row before it is a file); `Some(None)` = a row whose writer is
/// unknown, never claimed; else the row's last writer decides.
fn written_here(writer: Option<&Option<replica::PeerId>>, mine: Option<&replica::PeerId>) -> bool {
    match writer {
        None => true,
        Some(w) => w.is_some() && w.as_ref() == mine,
    }
}

/// What `mcp: <name> home is <…>` says.
fn home_text(home: Option<&Home>, me: Option<&Machine>) -> String {
    let Some(me) = me else {
        return "this machine (no mesh)".to_owned();
    };
    let mut text = match home.and_then(|h| Some((h.engine.as_deref()?, h.name.as_deref()))) {
        Some((id, _)) if id == me.id => me.name.clone(),
        Some((id, name)) => name.map_or_else(|| format!("engine {id}"), str::to_owned),
        // Another engine wrote it, or the claim round could not read the replica.
        None => "not claimed yet".to_owned(),
    };
    if home.is_some_and(|h| h.everywhere) {
        text.push_str(", runs everywhere");
    }
    text
}

/// 187: a start that failed because the command (or its `cwd`) is not on this
/// machine: the reason, else `None`.
fn missing_here(spec: &ServerSpec, e: &anyhow::Error, machine: &str) -> Option<String> {
    let Transport::Stdio { command, cwd, .. } = &spec.transport else {
        return None;
    };
    let enoent = e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    });
    enoent.then(|| match cwd {
        Some(c) if !c.is_dir() => format!("{} does not exist on {machine}", c.display()),
        _ => format!("{} is not installed on {machine}", secrets::redact(command)),
    })
}

/// Wait after the `failures`-th failure in a row: 30 s, doubling, capped at 30 min.
fn backoff(failures: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(RETRY_CAP)
}

/// Risk from the remote tool's annotations ([`risk_from_hints`]).
fn annotated(t: &rmcp::model::Tool) -> Risk {
    let a = t.annotations.as_ref();
    risk_from_hints(
        a.and_then(|a| a.read_only_hint),
        a.and_then(|a| a.destructive_hint),
    )
}

/// Risk from MCP tool annotations (216 §8 uses it for manifest tools): `readOnlyHint` →
/// read-only, `destructiveHint` → destructive, else mutating. rmcp's `is_destructive()` reads an
/// *unset* hint as destructive; we do not (12 §5): most servers set nothing, and
/// `tools.policy.mutating = ask` already prompts. A server that means destructive says so.
pub fn risk_from_hints(read_only: Option<bool>, destructive: Option<bool>) -> Risk {
    if read_only == Some(true) {
        Risk::ReadOnly
    } else if destructive == Some(true) {
        Risk::Destructive
    } else {
        Risk::Mutating
    }
}

type Service = Arc<RunningService<RoleClient, client::McpClientHandler>>;

/// Per-`(server, env_key)` MCP instances spawned for sessions with active
/// environments (232 §6). Bare sessions never touch this pool.
#[derive(Default)]
struct EnvMcpPool {
    inner: tokio::sync::Mutex<EnvMcpPoolInner>,
}

#[derive(Default)]
struct EnvMcpPoolInner {
    instances: HashMap<(String, String), EnvMcpEntry>,
    /// Per-session invalidation generation bumped by [`EnvMcpPool::close_session`] (M6)
    /// so an in-flight `connect_with_overlay` started before a reconcile cannot populate
    /// the pool after `CloseSessionEnvMcp` has run.
    generations: HashMap<runtime::SessionId, u64>,
}

struct EnvMcpEntry {
    service: Service,
    sessions: HashSet<runtime::SessionId>,
    policy_file: Option<PathBuf>,
}

impl EnvMcpPool {
    async fn get_or_connect(
        &self,
        server: &str,
        spec: &ServerSpec,
        auth_dir: &Path,
        overlay: &crate::spawn_wrap::SessionOverlay,
        session: runtime::SessionId,
        allow_private_network: bool,
    ) -> anyhow::Result<Service> {
        let env_key = if overlay.guarded {
            format!("{}@{session}", overlay.env_names.join(","))
        } else {
            overlay.env_names.join(",")
        };
        let key = (server.to_owned(), env_key);
        let gen_before = {
            let mut guard = self.inner.lock().await;
            if let Some(entry) = guard.instances.get_mut(&key) {
                entry.sessions.insert(session);
                return Ok(Arc::clone(&entry.service));
            }
            guard.generations.get(&session).copied().unwrap_or(0)
        };
        let (service, policy_file) = tokio::time::timeout(
            CONNECT_TIMEOUT,
            connect_with_overlay(
                server,
                spec,
                auth_dir,
                overlay,
                session,
                allow_private_network,
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("env MCP connect timed out after {CONNECT_TIMEOUT:?}"))??;
        let mut guard = self.inner.lock().await;
        let gen_now = guard.generations.get(&session).copied().unwrap_or(0);
        if gen_now != gen_before {
            if let Some(p) = policy_file {
                let _ = std::fs::remove_file(p);
            }
            drop(service);
            anyhow::bail!(
                "environment changed while connecting MCP server `{server}`; retry the call"
            );
        }
        match guard.instances.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut occ) => {
                if let Some(p) = policy_file {
                    let _ = std::fs::remove_file(p);
                }
                drop(service);
                occ.get_mut().sessions.insert(session);
                Ok(Arc::clone(&occ.get().service))
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                let mut sessions = HashSet::new();
                sessions.insert(session);
                let svc = Arc::clone(&service);
                vac.insert(EnvMcpEntry {
                    service,
                    sessions,
                    policy_file,
                });
                Ok(svc)
            }
        }
    }

    async fn close_session(&self, session: runtime::SessionId) -> usize {
        let mut guard = self.inner.lock().await;
        let epoch = guard.generations.entry(session).or_insert(0);
        *epoch = epoch.wrapping_add(1);
        let mut removed = Vec::new();
        for (key, entry) in guard.instances.iter_mut() {
            entry.sessions.remove(&session);
            if entry.sessions.is_empty() {
                removed.push(key.clone());
            }
        }
        let count = removed.len();
        for key in removed {
            if let Some(entry) = guard.instances.remove(&key) {
                if let Some(p) = entry.policy_file {
                    let _ = std::fs::remove_file(p);
                }
                drop(entry.service);
            }
        }
        count
    }

    #[cfg(test)]
    async fn generation_of(&self, session: runtime::SessionId) -> u64 {
        self.inner
            .lock()
            .await
            .generations
            .get(&session)
            .copied()
            .unwrap_or(0)
    }
}

/// A remote tool. Holds the connection alive through `service`. Its
/// `spec.risk` is the only thing the registry gates on (12 §5).
struct McpTool {
    spec: ToolSpec,
    server: String,
    remote_name: String,
    service: Service,
    timeouts: client::CallTimeouts,
    source: ToolSource,
    /// [`ServerSpec::origin`] of the owning server; private to the identity hash.
    origin: String,
    /// `<data_dir>/mcp/images`; validated ≤ 5 MiB image blocks land in `<images>/<session>/`.
    images: PathBuf,
    /// `<data_dir>/mcp/media`; audio, embedded blobs, > 5 MiB or degraded images,
    /// and materialized `resource_link`s land in `<media>/<session>/`.
    media: PathBuf,
    /// Owning MCP server name (for env overlay lookup).
    server_name: String,
    /// Owning server spec (for spawning per-env instances on demand).
    server_spec: ServerSpec,
    /// `<data_dir>/oauth/mcp` for per-env HTTP OAuth lookup.
    auth_dir: PathBuf,
    /// `web.allow_private_network` default for per-env HTTP OAuth requests.
    allow_private_network: bool,
    /// Shared per-`(server, env)` instance pool.
    env_pool: Arc<EnvMcpPool>,
    /// Design 246: parsed `_meta.ui` (`resourceUri`, `model_visible`, `app_callable`).
    app_meta: apps::McpAppToolMeta,
    /// Shared per-`(server, uri)` `ui://` HTML resource cache.
    app_cache: Arc<apps::McpAppResourceCache>,
}

impl ErasedTool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn source(&self) -> ToolSource {
        self.source.clone()
    }

    fn origin(&self) -> String {
        self.origin.clone()
    }

    fn model_visible(&self) -> bool {
        self.app_meta.model_visible
    }

    fn app_callable(&self) -> bool {
        self.app_meta.app_callable
    }

    fn mcp_app_resource_uri(&self) -> Option<&str> {
        self.app_meta.resource_uri.as_deref()
    }

    fn call(&self, args: Value, cx: ToolCx) -> BoxFuture<'_, anyhow::Result<ToolOutput>> {
        Box::pin(async move {
            let arguments = match args {
                Value::Object(m) => m,
                Value::Null => Default::default(),
                other => anyhow::bail!("arguments must be a JSON object, got {other}"),
            };
            let params = CallToolRequestParams::new(self.remote_name.clone())
                .with_arguments(arguments.clone());
            let service = match crate::spawn_wrap::fetch_session_overlay(cx.session).await? {
                Some(ov) if ov.guarded => {
                    if !ov.mcp_servers.iter().any(|s| s == &self.server_name) {
                        let env_label = if ov.env_names.is_empty() {
                            "environment".to_owned()
                        } else {
                            ov.env_names.join(", ")
                        };
                        anyhow::bail!(
                            "denied by environment {env_label}: MCP server `{}` is not granted by active environments",
                            self.server_name
                        );
                    }
                    self.env_pool
                        .get_or_connect(
                            &self.server_name,
                            &self.server_spec,
                            &self.auth_dir,
                            &ov,
                            cx.session,
                            self.allow_private_network,
                        )
                        .await?
                }
                Some(ov) if ov.mcp_env.contains_key(&self.server_name) => {
                    self.env_pool
                        .get_or_connect(
                            &self.server_name,
                            &self.server_spec,
                            &self.auth_dir,
                            &ov,
                            cx.session,
                            self.allow_private_network,
                        )
                        .await?
                }
                _ => Arc::clone(&self.service),
            };
            let result =
                client::call_tool(&service, &self.server, params, self.timeouts, &cx).await?;
            // Design 246: capture raw CallToolResult (and fetch/cache any `ui://` view resource)
            // before `materialize_output` flattens content blocks for the model.
            let should_capture =
                self.app_meta.resource_uri.is_some() || cx.call_id.starts_with("mcp-app:");
            if should_capture {
                let (resource, resource_error) = if let Some(uri) = &self.app_meta.resource_uri {
                    if let Some(cached) = self.app_cache.get(&self.server, uri) {
                        (Some((*cached).clone()), None)
                    } else {
                        match apps::fetch_app_resource(&service, uri).await {
                            Ok(res) => {
                                let arc = self.app_cache.insert(&self.server, res);
                                (Some((*arc).clone()), None)
                            }
                            Err(err) => {
                                tracing::warn!(
                                    server = %self.server,
                                    tool = %self.remote_name,
                                    uri = %uri,
                                    error = %err,
                                    "mcp app: failed to fetch ui:// resource"
                                );
                                (None, Some(err.to_string()))
                            }
                        }
                    }
                } else {
                    (None, None)
                };
                apps::put_mcp_app_capture(
                    cx.session,
                    cx.call_id.clone(),
                    apps::capture_from_result(
                        self.server.clone(),
                        self.remote_name.clone(),
                        &result,
                        resource,
                        resource_error,
                    ),
                );
            }
            let session = cx.session.to_string();
            let prov_ctx = ProvenanceContext {
                server: &self.server,
                tool: &self.remote_name,
                args: &arguments,
            };
            Ok(materialize_output(
                result,
                &self.images.join(&session),
                &self.media.join(&session),
                Some(&service),
                Some(&prov_ctx),
                &cx,
            )
            .await)
        })
    }
}

/// Longest base64 text that can decode to [`images::MAX_IMAGE_BYTES`].
const MAX_IMAGE_BASE64: usize = (images::MAX_IMAGE_BYTES as usize).div_ceil(3) * 4;
/// Largest inline binary payload (audio, embedded blob, or >5 MiB image) decoded
/// from a single MCP content block (256 MiB).
const MAX_MEDIA_BYTES: usize = 256 * 1024 * 1024;
/// Longest base64 text that can decode to [`MAX_MEDIA_BYTES`].
const MAX_MEDIA_BASE64: usize = MAX_MEDIA_BYTES.div_ceil(3) * 4;

/// Decode one image block (52 §7.1): size is bounded on the encoded text
/// before anything is allocated; content is validated by [`images::save`].
/// The error never quotes the payload.
fn image_block(data: &str, mime: &str, dir: &Path) -> anyhow::Result<PathBuf> {
    if data.len() > MAX_IMAGE_BASE64 {
        anyhow::bail!("exceeds {} MB", images::MAX_IMAGE_BYTES >> 20);
    }
    let bytes = BASE64
        .decode(data)
        .map_err(|_| anyhow::anyhow!("data is not base64"))?;
    images::save(&bytes, mime, dir)
}

/// Decode a base64 media payload (bounded by [`MAX_MEDIA_BASE64`] before allocation)
/// and materialize it under `media_dir` with a magic-byte-sniffed extension.
fn decode_and_save_media(
    data: &str,
    declared_mime: Option<&str>,
    media_dir: &Path,
) -> anyhow::Result<(PathBuf, String, media::MediaKind, usize)> {
    if data.len() > MAX_MEDIA_BASE64 {
        anyhow::bail!("exceeds {} MB", MAX_MEDIA_BYTES >> 20);
    }
    let bytes = BASE64
        .decode(data)
        .map_err(|_| anyhow::anyhow!("data is not base64"))?;
    let len = bytes.len();
    let (path, mime, kind) = media::save_media_blob(&bytes, declared_mime, media_dir)?;
    Ok((path, mime, kind, len))
}

/// `true` when `uri` parses as an absolute `http` or `https` URL.
fn is_http_url(uri: &str) -> bool {
    reqwest::Url::parse(uri).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// Replace every string in `v` that is exactly one of `payloads` (a media
/// block's base64 the server repeated in `structuredContent`) with the
/// matching file path. Exact known strings only; nothing is scanned for.
fn replace_payloads(v: &mut Value, payloads: &[(String, PathBuf)]) {
    match v {
        Value::String(s) => {
            if let Some((_, p)) = payloads.iter().find(|(d, _)| d == s) {
                *s = p.display().to_string();
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| replace_payloads(v, payloads)),
        Value::Object(o) => o.values_mut().for_each(|v| replace_payloads(v, payloads)),
        _ => {}
    }
}

/// Merge materialized file metadata and downloadable `resource_link` URLs into
/// `structured` without clobbering server-supplied fields.
fn attach_structured_media(
    structured: &mut Option<Value>,
    files: &[PathBuf],
    materialized: Vec<Value>,
    downloadable_urls: Vec<Value>,
) {
    if materialized.is_empty() && downloadable_urls.is_empty() {
        return;
    }
    let files_json: Vec<Value> = files
        .iter()
        .map(|p| Value::String(p.display().to_string()))
        .collect();
    let obj = match structured {
        Some(Value::Object(map)) => map,
        Some(other) => {
            let prev = other.take();
            let mut map = serde_json::Map::new();
            map.insert("result".to_owned(), prev);
            *structured = Some(Value::Object(map));
            match structured.as_mut() {
                Some(Value::Object(m)) => m,
                _ => unreachable!(),
            }
        }
        None => {
            *structured = Some(Value::Object(serde_json::Map::new()));
            match structured.as_mut() {
                Some(Value::Object(m)) => m,
                _ => unreachable!(),
            }
        }
    };
    if !files_json.is_empty() {
        obj.entry("files".to_owned())
            .or_insert_with(|| Value::Array(files_json));
    }
    if !materialized.is_empty() {
        obj.entry("media".to_owned())
            .or_insert_with(|| Value::Array(materialized));
    }
    if !downloadable_urls.is_empty() {
        obj.entry("downloadable_urls".to_owned())
            .or_insert_with(|| Value::Array(downloadable_urls));
    }
}

/// Invocation metadata passed into [`materialize_output`] so every saved file
/// receives a `<file>.provenance.json` sidecar.
struct ProvenanceContext<'a> {
    server: &'a str,
    tool: &'a str,
    args: &'a serde_json::Map<String, Value>,
}

/// Materialize one `BlobResourceContents` into `media_dir`.
#[allow(clippy::too_many_arguments)]
fn materialize_blob_resource(
    uri: &str,
    declared_mime: Option<&str>,
    blob: &str,
    media_dir: &Path,
    lines: &mut Vec<String>,
    files: &mut Vec<PathBuf>,
    materialized: &mut Vec<Value>,
    payloads: &mut Vec<(String, PathBuf)>,
    prov_targets: &mut Vec<(PathBuf, Option<String>)>,
) {
    match decode_and_save_media(blob, declared_mime, media_dir) {
        Ok((path, mime, kind, bytes)) => {
            lines.push(format!("resource {uri} saved to {}", path.display()));
            files.push(path.clone());
            prov_targets.push((path.clone(), Some(uri.to_owned())));
            materialized.push(serde_json::json!({
                "path": path.display().to_string(),
                "mime": mime,
                "bytes": bytes,
                "kind": kind.as_str(),
                "uri": uri,
            }));
            payloads.push((blob.to_owned(), path));
        }
        Err(e) => {
            lines.push(format!("[resource {uri} could not be saved: {e}]"));
        }
    }
}

/// The model-facing form of a `tools/call` result:
/// - Text blocks and text resources pass through.
/// - Valid images ≤ 5 MiB land in `images_dir`; oversized (> 5 MiB) or invalid
///   images degrade to a saved file in `media_dir` instead of failing the call.
/// - Audio blocks and embedded blob resources land in `media_dir` with sniffed
///   extensions and are returned in both `ToolOutput.files` and `structured`.
/// - `resource_link` blocks with `http(s)` schemes are surfaced as downloadable
///   URLs in `structured["downloadable_urls"]`; non-`http(s)` links are fetched
///   from the same server via `resources/read` and materialized.
/// - Every saved file receives a `<file>.provenance.json` sidecar when
///   `prov_ctx` is provided.
/// - Base64 payloads repeated verbatim in `structuredContent` are replaced by
///   their saved file paths.
async fn materialize_output(
    result: rmcp::model::CallToolResult,
    images_dir: &Path,
    media_dir: &Path,
    service: Option<&Service>,
    prov_ctx: Option<&ProvenanceContext<'_>>,
    cx: &ToolCx,
) -> ToolOutput {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut lines: Vec<String> = Vec::with_capacity(result.content.len());
    let mut materialized: Vec<Value> = Vec::new();
    let mut downloadable_urls: Vec<Value> = Vec::new();
    let mut payloads: Vec<(String, PathBuf)> = Vec::new();
    let mut prov_targets: Vec<(PathBuf, Option<String>)> = Vec::new();

    for (i, block) in result.content.iter().enumerate() {
        match block {
            ContentBlock::Text(t) => lines.push(t.text.clone()),
            ContentBlock::Image(img) => match image_block(&img.data, &img.mime_type, images_dir) {
                Ok(path) => {
                    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    lines.push(format!("image saved to {}", path.display()));
                    files.push(path.clone());
                    prov_targets.push((path.clone(), None));
                    materialized.push(serde_json::json!({
                        "path": path.display().to_string(),
                        "mime": img.mime_type,
                        "bytes": bytes,
                        "kind": "image",
                    }));
                    payloads.push((img.data.clone(), path));
                }
                Err(reason) => {
                    // Degrade this one block to a saved file under `media_dir`
                    // instead of failing the whole tool call.
                    let saved = decode_and_save_media(&img.data, Some(&img.mime_type), media_dir)
                        .or_else(|_| {
                            if img.data.len() > MAX_MEDIA_BYTES {
                                anyhow::bail!("exceeds {} MB", MAX_MEDIA_BYTES >> 20);
                            }
                            let raw = img.data.as_bytes();
                            let (path, mime, kind) = media::save_media_blob(
                                raw,
                                Some("application/octet-stream"),
                                media_dir,
                            )?;
                            Ok((path, mime, kind, raw.len()))
                        });
                    match saved {
                        Ok((path, mime, kind, bytes)) => {
                            lines.push(format!(
                                "image saved to {} (saved as file: {reason})",
                                path.display()
                            ));
                            files.push(path.clone());
                            prov_targets.push((path.clone(), None));
                            materialized.push(serde_json::json!({
                                "path": path.display().to_string(),
                                "mime": mime,
                                "bytes": bytes,
                                "kind": kind.as_str(),
                                "degraded": true,
                                "note": reason.to_string(),
                            }));
                            payloads.push((img.data.clone(), path));
                        }
                        Err(save_err) => {
                            lines.push(format!(
                                "[content block {i}: {} image could not be saved ({reason}; {save_err})]",
                                img.mime_type
                            ));
                        }
                    }
                }
            },
            ContentBlock::Audio(a) => {
                match decode_and_save_media(&a.data, Some(&a.mime_type), media_dir) {
                    Ok((path, mime, _, bytes)) => {
                        lines.push(format!("audio saved to {}", path.display()));
                        files.push(path.clone());
                        prov_targets.push((path.clone(), None));
                        materialized.push(serde_json::json!({
                            "path": path.display().to_string(),
                            "mime": mime,
                            "bytes": bytes,
                            "kind": "audio",
                        }));
                        payloads.push((a.data.clone(), path));
                    }
                    Err(e) => {
                        lines.push(format!(
                            "[content block {i}: audio {} could not be saved: {e}]",
                            a.mime_type
                        ));
                    }
                }
            }
            ContentBlock::Resource(r) => match &r.resource {
                rmcp::model::ResourceContents::TextResourceContents { text, .. } => {
                    lines.push(text.clone());
                }
                rmcp::model::ResourceContents::BlobResourceContents {
                    uri,
                    mime_type,
                    blob,
                    ..
                } => {
                    materialize_blob_resource(
                        uri,
                        mime_type.as_deref(),
                        blob,
                        media_dir,
                        &mut lines,
                        &mut files,
                        &mut materialized,
                        &mut payloads,
                        &mut prov_targets,
                    );
                }
                _ => lines.push(serde_json::to_string(block).unwrap_or_default()),
            },
            ContentBlock::ResourceLink(link) => {
                if is_http_url(&link.uri) {
                    let mut entry = serde_json::Map::new();
                    entry.insert("url".to_owned(), Value::String(link.uri.clone()));
                    entry.insert("name".to_owned(), Value::String(link.name.clone()));
                    if let Some(title) = &link.title {
                        entry.insert("title".to_owned(), Value::String(title.clone()));
                    }
                    if let Some(desc) = &link.description {
                        entry.insert("description".to_owned(), Value::String(desc.clone()));
                    }
                    if let Some(mime) = &link.mime_type {
                        entry.insert("mime_type".to_owned(), Value::String(mime.clone()));
                    }
                    if let Some(size) = link.size {
                        entry.insert("size".to_owned(), Value::from(size));
                    }
                    downloadable_urls.push(Value::Object(entry));
                    match link.mime_type.as_deref() {
                        Some(mime) => lines.push(format!(
                            "resource link (downloadable URL, {mime}): {}",
                            link.uri
                        )),
                        None => {
                            lines.push(format!("resource link (downloadable URL): {}", link.uri))
                        }
                    }
                } else if let Some(svc) = service {
                    let req = rmcp::model::ReadResourceRequestParams::new(link.uri.clone());
                    let read_res = tokio::select! {
                        biased;
                        () = cx.cancel.cancelled() => Err(anyhow::anyhow!("cancelled")),
                        r = svc.read_resource(req) => r.map_err(anyhow::Error::from),
                    };
                    match read_res {
                        Ok(res) => {
                            for content in res.contents {
                                match content {
                                    rmcp::model::ResourceContents::TextResourceContents {
                                        text,
                                        ..
                                    } => lines.push(text),
                                    rmcp::model::ResourceContents::BlobResourceContents {
                                        uri,
                                        mime_type,
                                        blob,
                                        ..
                                    } => {
                                        let effective_mime =
                                            mime_type.as_deref().or(link.mime_type.as_deref());
                                        materialize_blob_resource(
                                            &uri,
                                            effective_mime,
                                            &blob,
                                            media_dir,
                                            &mut lines,
                                            &mut files,
                                            &mut materialized,
                                            &mut payloads,
                                            &mut prov_targets,
                                        );
                                    }
                                    other => {
                                        lines.push(
                                            serde_json::to_string(&other).unwrap_or_default(),
                                        );
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(uri = %link.uri, error = %e, "mcp resources/read failed");
                            lines.push(format!(
                                "[resource_link {} could not be read: {e}]",
                                link.uri
                            ));
                        }
                    }
                } else {
                    lines.push(serde_json::to_string(block).unwrap_or_default());
                }
            }
            other => lines.push(serde_json::to_string(other).unwrap_or_default()),
        }
    }

    let mut structured = result.structured_content;
    if let Some(s) = structured.as_mut().filter(|_| !payloads.is_empty()) {
        replace_payloads(s, &payloads);
    }

    if let Some(ctx) = prov_ctx {
        for (path, source_url) in &prov_targets {
            let mut prov = provenance::Provenance::from_mcp_call(
                ctx.server,
                ctx.tool,
                ctx.args,
                source_url.as_deref(),
            );
            prov.enrich_from_structured(structured.as_ref());
            if let Err(e) = provenance::write_sidecar(path, &prov) {
                tracing::warn!(
                    path = %path.display(),
                    server = %ctx.server,
                    tool = %ctx.tool,
                    error = %e,
                    "mcp: failed to write provenance sidecar"
                );
            }
        }
    }

    attach_structured_media(&mut structured, &files, materialized, downloadable_urls);

    ToolOutput {
        content: lines.join("\n"),
        is_error: result.is_error.unwrap_or(false),
        structured,
        files,
    }
}

/// Synchronous result materializer used by unit tests without a live MCP server.
#[cfg(test)]
fn output(result: rmcp::model::CallToolResult, dir: &Path) -> ToolOutput {
    output_with_dirs(result, dir, &dir.join("media"))
}

#[cfg(test)]
fn output_with_dirs(
    result: rmcp::model::CallToolResult,
    images_dir: &Path,
    media_dir: &Path,
) -> ToolOutput {
    let cx = ToolCx {
        session: runtime::SessionId::new(),
        call_id: "test".into(),
        quiet: false,
        resources: crate::resources::SessionResources::durable_arc(images_dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    };
    futures::executor::block_on(materialize_output(
        result, images_dir, media_dir, None, None, &cx,
    ))
}

/// A connected server. Dropping `service` ends the child process / session.
struct Running {
    spec: ServerSpec,
    service: Service,
    /// Remote tool list, kept so a gates change can re-register without a round trip.
    remote: Vec<rmcp::model::Tool>,
    /// Remote name → registered name, for what is currently registered from this server.
    tools: BTreeMap<String, String>,
    /// Design 246: remote tool name → parsed `_meta.ui` for tools whose visibility includes `"app"`.
    app_tools: BTreeMap<String, apps::McpAppToolMeta>,
}

#[derive(Default)]
struct State {
    running: HashMap<String, Running>,
    /// Servers with a connect task in flight.
    pending: HashSet<String>,
    gates: Gates,
    /// `homes.yaml` as of the last reconcile (plus this engine's claims).
    homes: Homes,
    /// Non-MCP (`Native` and `Plugin`) tool names, refreshed live from
    /// [`ToolRegistry`] on every [`register`] pass; always win a clash.
    natives: HashSet<String>,
    /// Whether this actor has attached its weak reference to `registry` via
    /// [`AttachMcp`] so reverse-race collisions trigger [`ReRegister`].
    attached: bool,
    /// Last connect / list_tools failure per desired server; cleared on success
    /// or when the server leaves the files.
    errors: HashMap<String, String>,
    /// Servers that answered 401 on connect: the `WWW-Authenticate` challenge,
    /// consumed by [`McpLogin`]. Cleared with `errors`.
    login: HashMap<String, String>,
    /// 187: failed starts waiting out their backoff; dropped when the entry
    /// changes or the server stops being wanted here.
    retry: HashMap<String, Retry>,
    /// 187: the state each server was last logged in, so a line is written per change, not per attempt.
    said: HashMap<String, String>,
    /// 187: the home each server was last logged with (`mcp: <name> home is <machine>`).
    told: HashMap<String, String>,
    /// 187: why `homes.yaml` or the replica could not be read, logged once
    /// per distinct problem; `None` while both read fine.
    unreadable: Option<String>,
    /// 187: when the one pending reconcile for `unreadable` fires.
    unreadable_retry: Option<tokio::time::Instant>,
    /// 187: servers running here while their home is not paired (logged once each).
    adopted: HashSet<String>,
    /// [`StartServer`] callers waiting for a pending connect to settle.
    waiters: HashMap<String, Vec<ReplySender<Result<(), String>>>>,
    /// [`McpLogin`]s waiting on the browser, one per server; a second one ends the first.
    logins: ::oauth::Logins,
    /// Per-`(server, env)` MCP instances for active session environments (232 §6).
    env_pool: Arc<EnvMcpPool>,
    /// Design 246: in-memory LRU cache of validated `ui://` resources per `(server, uri)`.
    app_cache: Arc<apps::McpAppResourceCache>,
    /// Whether legacy `<data_dir>/oauth/mcp/*.json` files have been migrated into the vault.
    migrated: bool,
}

/// 187: a failed start and when the next one may run.
struct Retry {
    spec: ServerSpec,
    /// Failures in a row.
    failures: u32,
    due: tokio::time::Instant,
    /// `Some(reason)`: the command (or `cwd`) is not on this machine.
    unavailable: Option<String>,
}

/// Event: a reconcile snapshot, published every time a server changes state
/// (also mid-reconcile as each connect settles). UIs show it as a status
/// line; `connecting` empty means the reconcile is over.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct McpProgress {
    /// Servers still being connected, sorted.
    pub connecting: Vec<String>,
    /// Connected servers, sorted.
    pub connected: Vec<String>,
    /// Servers whose last connect failed, sorted.
    pub failed: Vec<String>,
    /// 187: why `mcp/homes.yaml` (or the replica) could not be read; homes stay
    /// as they were and nothing is written to it until it reads again.
    pub homes_problem: Option<String>,
}

impl wire::WireEvent for McpProgress {
    const TOPIC: &'static str = "tools.mcp-progress";
    const VERSION: u32 = 1;
}

/// The MCP actor. Look up with `ActorRef::<Mcp>::lookup(MCP_ACTOR)`.
#[derive(kameo::Actor)]
pub struct Mcp {
    state: State,
    dir: PathBuf,
    /// `<data_dir>/oauth/mcp`; `<name>.json` holds a server's rmcp credentials.
    auth_dir: PathBuf,
    registry: ActorRef<ToolRegistry>,
    /// `tools.policy`, read at start alongside the registry's copy; only used
    /// to show what a tool's risk resolves to ([`McpToolInfo::action`]).
    policy: Policy,
    /// `web.allow_private_network` (default `true`, 16 §5): whether remote MCP
    /// OAuth requests may reach RFC 1918 / CGNAT / ULA addresses unless overridden
    /// per server. Cloud metadata endpoints stay refused either way.
    allow_private_network: bool,
    rt: Runtime,
    /// 187: this engine ([`set_machine`]); `None` without a mesh.
    machine: Option<Machine>,
    /// 187: this engine's replica origin, read once `replica.sqlite` exists.
    origin: Option<replica::PeerId>,
    /// 187: `mesh::is_paired` ([`set_paired_check`]); `None` = unknown.
    paired: Paired,
}

/// `tell` from [`set_machine`]: this engine's id or name, then reconcile.
struct SetMachine(Machine);

/// `tell` from the watcher: re-read `<data_dir>/mcp` and apply.
struct Reconcile;

/// `tell` from [`ToolRegistry`]: a non-MCP tool collided with or displaced an
/// MCP tool; recompute registrations against the live non-MCP tool set so
/// `r.tools` and [`McpToolInfo::registered`] match `<server>__<remote>`.
pub(crate) struct ReRegister;

/// `ask` → `usize`: close and drop any per-environment MCP instances held for
/// `session` and bump the registry's hidden-tools epoch (232 §5, M6).
#[derive(Clone, Copy, Debug)]
pub struct CloseSessionEnvMcp {
    /// Session whose per-env MCP instances should be torn down.
    pub session: runtime::SessionId,
}

impl Message<CloseSessionEnvMcp> for Mcp {
    type Reply = usize;

    async fn handle(&mut self, m: CloseSessionEnvMcp, _: &mut Context<Self, Self::Reply>) -> usize {
        let closed = self.state.env_pool.close_session(m.session).await;
        // M6: bump the registry hidden-tools epoch in lockstep with closing per-env MCP
        // instances so any cached session tool list immediately reflects the new env set.
        let _ = self.registry.tell(crate::BumpHiddenEpoch).await;
        closed
    }
}

/// M6 helper: trigger [`CloseSessionEnvMcp`] on the live [`Mcp`] actor (if running) and
/// [`crate::BumpHiddenEpoch`] on the live [`ToolRegistry`] actor (if running).
pub async fn invalidate_session_env_mcp(session: runtime::SessionId) -> usize {
    let closed = match ActorRef::<Mcp>::lookup(crate::MCP_ACTOR) {
        Ok(Some(mcp)) => mcp.ask(CloseSessionEnvMcp { session }).await.unwrap_or(0),
        _ => 0,
    };
    if let Ok(Some(reg)) = ActorRef::<ToolRegistry>::lookup(crate::REGISTRY_ACTOR) {
        let _ = reg.tell(crate::BumpHiddenEpoch).await;
    }
    closed
}

/// `ask` → `Vec<McpServer>`: every server the files want, sorted by name.
/// With a session, [`McpToolInfo::hidden`] reflects its [`crate::SetHidden`] state.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ListServers {
    /// Session whose in-memory hides to report; `None` reports none.
    pub session: Option<runtime::SessionId>,
}

/// `ask` → `Result<(), String>`: set (or clear with `gate: None`) a server
/// or tool line, rewrite `config.yaml`, reconcile now.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SetGate {
    /// Server name (file stem or entry key).
    pub server: String,
    /// `None` = the server line.
    pub tool: Option<String>,
    /// `None` removes the line (back to annotations).
    pub gate: Option<Gate>,
}

/// `ask` → `Result<(), String>`: drop one server's connection and tools, then
/// reconnect and re-register even though its entry is unchanged (a repo pull
/// rebuilt the binary). Err for a name no file wants.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Restart {
    /// Server name.
    pub name: String,
}

/// `ask` → `Result<(), String>`: (re)start one server this engine runs and wait
/// for it: a failed start waiting out its backoff is tried now, a pending one
/// awaited (bounded by [`CONNECT_TIMEOUT`]). `Ok` once it runs; Err with the
/// connect error, or why it does not run here (`off` in `mcp/config.yaml`,
/// homed elsewhere). Writes nothing: turning a server on or off for every chat
/// is [`SetGate`] (`off` stops it).
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct StartServer {
    /// Server name.
    pub name: String,
}

/// `ask` → `Result<McpServer, String>`: connect a new entry before writing
/// `<name>.json`, or reconnect an existing name using its saved entry without
/// rewriting its file or home. Connect + tools/list is bounded by 20 seconds.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AddServer {
    /// File stem and server name, `[a-z0-9][a-z0-9._-]*`.
    pub name: String,
    /// One server object: `command`/`args`/`env`/`cwd` or `url`/`headers`.
    pub entry: Value,
}

/// Outcome of a non-destructive [`TestServer`] connection probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum McpTestStatus {
    /// Connected and listed tools successfully.
    Connected,
    /// Server answered HTTP 401 with an OAuth challenge; save and log in to connect.
    AuthRequired,
    /// Connection or handshake failed.
    Failed,
}

/// Result of [`TestServer`]: no config file or tool registration is written.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct McpTestResult {
    /// Probe outcome.
    pub status: McpTestStatus,
    /// Sorted tool names advertised by the server when `status == Connected`.
    pub tools: Vec<String>,
    /// Redacted error detail when `status == Failed`.
    pub error: Option<String>,
}

/// `ask` → `Result<McpTestResult, String>`: validate and probe a candidate MCP
/// server entry without writing any file or registering its tools.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TestServer {
    /// Candidate server name, `[a-z0-9][a-z0-9._-]*`.
    pub name: String,
    /// One server object: `command`/`args`/`env`/`cwd` or `url`/`headers`/`oauth`.
    pub entry: Value,
}

/// `ask` → `Result<(), String>`: delete `<name>.json` when it is a bare entry,
/// otherwise set `"disabled": true` on the entry in its file; reconcile.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct RemoveServer {
    /// Server name.
    pub name: String,
}

/// `ask` → `Result<RepoInfo, String>`: `git clone --depth 1` into
/// `mcp/repos/<name>`.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AddRepo {
    /// Anything `git clone` accepts.
    pub url: String,
    /// Directory name; defaults to the URL's last segment minus `.git`.
    pub name: Option<String>,
}

/// A cloned server source.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct RepoInfo {
    /// Directory name under `mcp/repos/`.
    pub name: String,
    /// Absolute path of the clone.
    pub path: String,
    /// First 60 lines of its `README.md` / `README`; empty when none.
    pub readme: String,
}

/// `ask` → `Vec<SyncResult>`: `git pull --ff-only` every repo under
/// `mcp/repos/`; servers whose `cwd` is inside an updated repo are restarted.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SyncMcp;

/// `ask` → `Result<String, String>`: start an OAuth login for a remote server
/// and return the URL to open (the browser is also opened). On success the
/// server is restarted and connects with the saved tokens (visible as
/// [`McpProgress`]); on failure `failed` gains the server with a
/// `login failed` error.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct McpLogin {
    /// Server name.
    pub server: String,
}

/// `ask` → `Result<(), String>`: delete the server's tokens and restart it.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct McpLogout {
    /// Server name.
    pub server: String,
}

/// Where a server stands with OAuth.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum McpAuth {
    /// Stdio, hand-set header, or a remote that never asked.
    None,
    /// The server answered 401; `/login <name>`.
    Required,
    /// A token file exists.
    LoggedIn,
}

/// One server as the files want it.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct McpServer {
    /// Server name.
    pub name: String,
    /// False when `off` or connect failed; then `tools` is empty.
    pub connected: bool,
    /// Server line of `mcp/config.yaml`; `None` = each tool's annotations.
    pub gate: Option<Gate>,
    /// Remote tools, sorted by name.
    pub tools: Vec<McpToolInfo>,
    /// Name of the clone under `mcp/repos/` that holds the entry's `cwd`, if any.
    pub repo: Option<String>,
    /// OAuth standing (design doc 05 §3.1).
    pub auth: McpAuth,
    /// 187: mesh engine id of the home; `None` while no engine claimed it, or without a mesh.
    pub home: Option<String>,
    /// The home's name when it was stamped (a UI prefers the mesh's current name).
    pub home_name: Option<String>,
    /// The home is this engine (always, without a mesh).
    pub home_here: bool,
    /// Runs on every engine, not only at home.
    pub everywhere: bool,
    /// What the server does on this engine.
    pub state: McpState,
    /// Why, for `unavailable_here` and `error`.
    pub reason: Option<String>,
}

/// 187: a server's state on the engine asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum McpState {
    /// Connected; its tools are registered here.
    Running,
    /// A start is in flight.
    Connecting,
    /// Not started here: its home is another engine.
    Elsewhere,
    /// Turned off on this engine ([`McpHomeAction::OffHere`]).
    OffHere,
    /// `off` in `mcp/config.yaml`, on every engine.
    Off,
    /// Its command (or `cwd`) is not on this machine; retried with backoff.
    UnavailableHere,
    /// The last start failed; retried with backoff.
    Error,
}

/// 187: what [`SetMcpHome`] does to a server's line in `mcp/homes.yaml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum McpHomeAction {
    /// Start it on every engine.
    RunEverywhere,
    /// Start it at home only.
    OnlyHome,
    /// Make this engine its home.
    MoveHere,
    /// Never start it on this engine.
    OffHere,
    /// Undo [`McpHomeAction::OffHere`].
    OnHere,
}

/// `ask` → `Result<(), String>`: apply `action` to `server`'s home line,
/// rewrite `mcp/homes.yaml` (it replicates), reconcile now. Err for a name
/// no file wants, or on an engine without a mesh.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SetMcpHome {
    /// Server name.
    pub server: String,
    /// What to change.
    pub action: McpHomeAction,
}

/// One remote tool of a connected server.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct McpToolInfo {
    /// Remote tool name (also the registered name).
    pub name: String,
    /// Remote description.
    pub description: String,
    /// The tool's own line, if any.
    pub gate: Option<Gate>,
    /// Effective risk: tool line → server line → annotations.
    pub risk: Risk,
    /// What `tools.policy` does for `risk`; for display only.
    pub action: PolicyAction,
    /// Name in the registry: the remote name, or `<server>__<name>` when
    /// another server or a native offers the same name. `None` when `off`.
    pub registered: Option<String>,
    /// Hidden for the session asked about ([`crate::SetHidden`]).
    pub hidden: bool,
}

impl Message<Reconcile> for Mcp {
    type Reply = ();

    async fn handle(&mut self, _: Reconcile, ctx: &mut Context<Self, Self::Reply>) {
        self.reconcile(ctx.actor_ref()).await;
    }
}

/// Design 246: resolve `(server, remote_tool)` for an MCP App `tools/call`.
/// Verifies `server` is connected, not `Gate::Off`, `remote_tool` exists on `server`,
/// its gate is not `Gate::Off`, and its `_meta.ui.visibility` includes `"app"`.
/// Returns the tool's registered name in [`ToolRegistry`].
#[derive(Clone, Debug)]
pub struct ResolveAppTool {
    /// Owning MCP server (bound strictly from `mcp_app_views`).
    pub server: String,
    /// Remote MCP tool name requested by the view.
    pub remote_tool: String,
}

impl Message<ResolveAppTool> for Mcp {
    type Reply = Result<String, String>;

    async fn handle(
        &mut self,
        m: ResolveAppTool,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<String, String> {
        if self.state.gates.server_off(&m.server) {
            return Err("MCP server is disabled".to_owned());
        }
        if self.state.gates.for_tool(&m.server, &m.remote_tool) == Some(Gate::Off) {
            return Err(format!("tool `{}` is disabled", m.remote_tool));
        }
        let Some(r) = self.state.running.get(&m.server) else {
            return Err("MCP server disconnected".to_owned());
        };
        if !r.app_tools.contains_key(&m.remote_tool) {
            return Err(format!(
                "tool `{}` is not callable by MCP App on `{}`",
                m.remote_tool, m.server
            ));
        }
        r.tools
            .get(&m.remote_tool)
            .cloned()
            .ok_or_else(|| format!("tool `{}` is not registered", m.remote_tool))
    }
}

/// Design 246: proxy an MCP App view's `resources/read` to its owning `server`,
/// enforcing environment allowlists, a 5 MiB response cap, and vault redaction.
#[derive(Clone, Debug)]
pub struct ReadAppResource {
    /// Owning MCP server (bound strictly from `mcp_app_views`).
    pub server: String,
    /// Owning session (for environment overlay lookup).
    pub session: runtime::SessionId,
    /// Resource URI to read.
    pub uri: String,
}

impl Message<ReadAppResource> for Mcp {
    type Reply = DelegatedReply<Result<apps::McpAppReadResourceResult, String>>;

    async fn handle(
        &mut self,
        m: ReadAppResource,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        if self.state.gates.server_off(&m.server) {
            tx.send(Err("MCP server is disabled".to_owned()));
            return reply;
        }
        let Some(r) = self.state.running.get(&m.server) else {
            tx.send(Err("MCP server disconnected".to_owned()));
            return reply;
        };
        let default_service = Arc::clone(&r.service);
        let server_spec = r.spec.clone();
        let auth_dir = self.auth_dir.clone();
        let env_pool = Arc::clone(&self.state.env_pool);
        let allow_private_network = self.allow_private_network;
        tokio::spawn(async move {
            let res = async {
                let service = match crate::spawn_wrap::fetch_session_overlay(m.session)
                    .await
                    .map_err(|e| format!("environment check failed: {e}"))?
                {
                    Some(ov) if ov.guarded => {
                        if !ov.mcp_servers.iter().any(|s| s == &m.server) {
                            let env_label = if ov.env_names.is_empty() {
                                "environment".to_owned()
                            } else {
                                ov.env_names.join(", ")
                            };
                            return Err(format!(
                                "denied by environment {env_label}: MCP server `{}` is not granted by active environments",
                                m.server
                            ));
                        }
                        env_pool
                            .get_or_connect(
                                &m.server,
                                &server_spec,
                                &auth_dir,
                                &ov,
                                m.session,
                                allow_private_network,
                            )
                            .await
                            .map_err(|e| format!("MCP server connect failed: {e}"))?
                    }
                    Some(ov) if ov.mcp_env.contains_key(&m.server) => env_pool
                        .get_or_connect(
                            &m.server,
                            &server_spec,
                            &auth_dir,
                            &ov,
                            m.session,
                            allow_private_network,
                        )
                        .await
                        .map_err(|e| format!("MCP server connect failed: {e}"))?,
                    _ => default_service,
                };
                let read = tokio::time::timeout(
                    std::time::Duration::from_secs(15),
                    service.read_resource(rmcp::model::ReadResourceRequestParams::new(
                        m.uri.clone(),
                    )),
                )
                .await
                .map_err(|_| format!("resources/read timed out for {}", m.uri))?
                .map_err(|e| format!("resources/read failed: {e}"))?;

                let mut total_bytes: usize = 0;
                let mut contents = Vec::with_capacity(read.contents.len());
                for item in read.contents {
                    let mut v = serde_json::to_value(&item)
                        .map_err(|e| format!("failed to encode resource content: {e}"))?;
                    total_bytes = total_bytes.saturating_add(v.to_string().len());
                    if total_bytes > apps::MAX_MCP_APP_RESOURCE_BYTES {
                        return Err(format!(
                            "resource exceeds {} MiB cap",
                            apps::MAX_MCP_APP_RESOURCE_BYTES >> 20
                        ));
                    }
                    crate::secrets::redact_value(&mut v);
                    contents.push(v);
                }
                Ok(apps::McpAppReadResourceResult { contents })
            }
            .await;
            tx.send(res);
        });
        reply
    }
}

impl Message<ReRegister> for Mcp {
    type Reply = ();

    async fn handle(&mut self, _: ReRegister, ctx: &mut Context<Self, Self::Reply>) {
        register(
            &mut self.state,
            &self.dir,
            &self.auth_dir,
            &self.registry,
            ctx.actor_ref(),
            self.allow_private_network,
        )
        .await;
    }
}

impl Mcp {
    /// One [`McpServer`] from the current state; `spec` is the file's entry
    /// when the server is not running; `hidden` is the session's hide set.
    fn server(
        &self,
        name: String,
        spec: Option<&ServerSpec>,
        hidden: &HashSet<String>,
    ) -> McpServer {
        let state = &self.state;
        let running = state.running.get(&name);
        // A whole-server hide covers every tool, registered now or later.
        let server_hidden = hidden.contains(&crate::registry::mcp_server_key(&name));
        let mut tools: Vec<McpToolInfo> = running
            .map(|r| {
                r.remote
                    .iter()
                    .map(|t| {
                        let tool = t.name.to_string();
                        let risk = risk_of(&state.gates, &name, t);
                        McpToolInfo {
                            gate: state.gates.own(&name, &tool),
                            risk,
                            action: self.policy.action(risk),
                            hidden: server_hidden
                                || r.tools.get(&tool).is_some_and(|n| hidden.contains(n)),
                            registered: r.tools.get(&tool).cloned(),
                            description: t.description.as_deref().unwrap_or_default().to_owned(),
                            name: tool,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        let home = state.homes.servers.get(&name);
        let me = self.machine.as_ref();
        let retry = state.retry.get(&name);
        let (run, reason) = if state.gates.server_off(&name) {
            (McpState::Off, None)
        } else if running.is_some() {
            (McpState::Running, None)
        } else {
            match place(home, me, (self.paired)().as_deref()) {
                Place::Elsewhere => (McpState::Elsewhere, None),
                Place::OffHere => (McpState::OffHere, None),
                Place::Here | Place::Adopted if state.pending.contains(&name) => {
                    (McpState::Connecting, None)
                }
                Place::Here | Place::Adopted => match (
                    retry.and_then(|r| r.unavailable.clone()),
                    state.errors.get(&name),
                ) {
                    (Some(why), _) => (
                        McpState::UnavailableHere,
                        Some(secrets::redact(&why).into_owned()),
                    ),
                    (None, Some(e)) => (McpState::Error, Some(secrets::redact(e).into_owned())),
                    (None, None) => (McpState::Connecting, None),
                },
            }
        };
        McpServer {
            connected: running.is_some(),
            gate: state.gates.for_server(&name),
            tools,
            auth: if state.login.contains_key(&name) {
                McpAuth::Required
            } else if oauth::has_credentials(&name, &self.auth_dir) {
                McpAuth::LoggedIn
            } else {
                McpAuth::None
            },
            repo: running
                .map(|r| &r.spec)
                .or(spec)
                .and_then(|s| repo_of(&self.dir, s)),
            home: home.and_then(|h| h.engine.clone()),
            home_name: home.and_then(|h| h.name.clone()),
            home_here: me
                .is_none_or(|m| home.and_then(|h| h.engine.as_deref()) == Some(m.id.as_str())),
            everywhere: home.is_some_and(|h| h.everywhere),
            state: run,
            reason,
            name,
        }
    }

    fn auth_path(&self, name: &str) -> PathBuf {
        self.auth_dir.join(format!("{name}.json"))
    }

    /// Err unless some file wants `name` (or it is still running).
    fn known(&self, name: &str) -> Result<(), String> {
        if self.state.running.contains_key(name) || desired(&self.dir).contains_key(name) {
            Ok(())
        } else {
            Err(format!("unknown mcp server `{name}`"))
        }
    }

    /// Answer the [`StartServer`] callers of every server no longer connecting:
    /// `Ok` when it runs, else why not (its last error, or its state).
    fn wake(&mut self) {
        let done: Vec<String> = self
            .state
            .waiters
            .keys()
            .filter(|n| !self.state.pending.contains(*n))
            .cloned()
            .collect();
        for name in done {
            let outcome = self.started(&name);
            for tx in self.state.waiters.remove(&name).unwrap_or_default() {
                tx.send(outcome.clone());
            }
        }
    }

    /// `Ok` when `name` runs here; else why not.
    fn started(&self, name: &str) -> Result<(), String> {
        if self.state.running.contains_key(name) {
            return Ok(());
        }
        let want = desired(&self.dir);
        let s = self.server(name.to_owned(), want.get(name), &HashSet::new());
        Err(s.reason.unwrap_or_else(|| match s.state {
            McpState::Off => format!("{name} is off"),
            McpState::Elsewhere => format!("{name} runs on another engine"),
            other => format!("{name} did not start ({other:?})"),
        }))
    }
}

/// The clone under `<dir>/repos/` containing the entry's `cwd`.
fn repo_of(dir: &Path, spec: &ServerSpec) -> Option<String> {
    git::owner(&dir.join("repos"), spec.cwd()?)
}

impl Message<ListServers> for Mcp {
    type Reply = Vec<McpServer>;

    async fn handle(
        &mut self,
        m: ListServers,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<McpServer> {
        let hidden = match m.session {
            Some(s) => self.registry.ask(HiddenTools(s)).await.unwrap_or_default(),
            None => HashSet::new(),
        };
        let want = desired(&self.dir);
        let names: BTreeSet<String> = want
            .keys()
            .chain(self.state.running.keys())
            .cloned()
            .collect();
        names
            .into_iter()
            .map(|name| {
                let spec = want.get(&name);
                let mut srv = self.server(name, spec, &hidden);
                if let Some(s) = m.session
                    && crate::spawn_wrap::session_unhides_mcp_server(s, &srv.name)
                {
                    for tool in &mut srv.tools {
                        tool.hidden = false;
                    }
                }
                srv
            })
            .collect()
    }
}

impl Message<SetGate> for Mcp {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetGate,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.known(&m.server)?;
        // Edit a copy and let `reconcile` load it from the file: it diffs the
        // file against `state.gates` to decide whether to re-register.
        let mut gates = self.state.gates.clone();
        gates.set(&m.server, m.tool.as_deref(), m.gate);
        let text = serde_yaml::to_string(&gates).map_err(|e| e.to_string())?;
        // Write-then-rename so the watcher never reads a half file.
        let path = self.dir.join("config.yaml");
        platform::files::write_atomic(&path, text.as_bytes())
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        self.reconcile(ctx.actor_ref()).await;
        Ok(())
    }
}

/// Pretty JSON, write-then-rename so the watcher never reads a half file.
fn write_json(path: &Path, json: &Value) -> Result<(), String> {
    platform::files::write_atomic(
        path,
        &serde_json::to_vec_pretty(json).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("write {}: {e}", path.display()))
}

impl Message<Restart> for Mcp {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: Restart,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.known(&m.name)?;
        self.restart(ctx.actor_ref(), &[m.name]).await;
        Ok(())
    }
}

impl Message<StartServer> for Mcp {
    type Reply = DelegatedReply<Result<(), String>>;

    async fn handle(
        &mut self,
        m: StartServer,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let outcome = match self.known(&m.name) {
            Err(e) => Err(e),
            Ok(()) => {
                // A failed start waiting out its backoff is tried again now.
                self.state.retry.remove(&m.name);
                self.reconcile(ctx.actor_ref()).await;
                if self.state.pending.contains(&m.name) {
                    if let Some(tx) = tx {
                        self.state.waiters.entry(m.name).or_default().push(tx);
                    }
                    return reply;
                }
                self.started(&m.name)
            }
        };
        if let Some(tx) = tx {
            tx.send(outcome);
        }
        reply
    }
}

impl Message<McpLogin> for Mcp {
    type Reply = Result<String, String>;

    async fn handle(
        &mut self,
        m: McpLogin,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Result<String, String> {
        let name = m.server;
        let Some(spec) = desired(&self.dir).remove(&name) else {
            return Err(format!("unknown mcp server `{name}`"));
        };
        let Transport::Http {
            url,
            oauth,
            allow_private_network,
            ..
        } = spec.transport
        else {
            return Err(format!("{name} is a stdio server; nothing to log in to"));
        };
        let allow_private = allow_private_network.unwrap_or(self.allow_private_network);
        let url = expand(&url).await.map_err(|e| format!("{name}: {e}"))?;
        let oauth = oauth
            .unwrap_or_default()
            .expand()
            .await
            .map_err(|e| format!("{name}: {e}"))?;
        let (want_port, redirect) = oauth.redirect()?;
        // Login pressed again: the waiting one ends and closes its listener before the bind.
        self.state.logins.cancel(&name).await;
        let (port, back) = ::oauth::callback(want_port)
            .await
            .map_err(|e| format!("{name}: {e}"))?;
        let mut manager = oauth::authorization_manager(url.as_str(), allow_private, None)
            .await
            .map_err(|e| e.to_string())?;
        manager.set_credential_store(oauth::McpCredStore::login(
            name.clone(),
            self.auth_path(&name),
        ));
        // Resolve before configuring the client (design doc 05 §6).
        let resolved = manager
            .resolve_metadata_from_challenge(self.state.login.get(&name).map(String::as_str))
            .await
            .map_err(|e| e.to_string())?;
        manager.set_metadata(resolved.metadata);
        let redirect = redirect.unwrap_or_else(|| format!("http://127.0.0.1:{port}/callback"));
        let mut req = AuthorizationRequest::new(redirect).with_client_name("theuth");
        if let Some(id) = oauth.client_id {
            req = req.with_preregistered_client(id);
            if let Some(s) = oauth.client_secret {
                req = req.with_client_secret(s);
            }
        }
        if !oauth.scopes.is_empty() {
            req = req.with_scopes(oauth.scopes);
        }
        let session = AuthorizationSession::new(manager, req)
            .await
            .map_err(|(_, e)| e.to_string())?;
        let url = session.get_authorization_url().to_owned();
        let me = ctx.actor_ref().clone();
        let login = async move {
            match tokio::time::timeout(::oauth::LOGIN_TIMEOUT, back).await {
                // rmcp exchanges the code and saves through `McpCredStore`.
                Ok(Ok(cb)) => session
                    .handle_callback_url(&cb)
                    .await
                    .map(drop)
                    .map_err(|e| e.to_string()),
                Ok(Err(e)) => Err(e),
                Err(_) => Err("timed out waiting for the browser".into()),
            }
        };
        // The one place a login's URL opens: the system browser, or the browser tile.
        let login = ::oauth::begin(
            ::oauth::Start {
                label: &name,
                url: &url,
                open: true,
            },
            login,
        )
        .await;
        self.state
            .logins
            .spawn(name.clone(), login, move |done| async move {
                match done {
                    Ok(()) => {
                        let _ = me.tell(Restart { name }).await;
                    }
                    Err(error) => {
                        let _ = me.tell(LoginFailed { name, error }).await;
                    }
                }
            });
        Ok(url)
    }
}

/// `tell` from a login task: the browser round trip or the code exchange failed.
struct LoginFailed {
    name: String,
    error: String,
}

impl Message<LoginFailed> for Mcp {
    type Reply = ();

    async fn handle(&mut self, m: LoginFailed, _: &mut Context<Self, Self::Reply>) {
        tracing::warn!(server = %m.name, error = %m.error, "mcp login failed");
        self.state.errors.insert(
            m.name.clone(),
            format!("{}: login failed: {}", m.name, m.error),
        );
        self.rt.publish(progress(&self.state)).await;
    }
}

impl Message<McpLogout> for Mcp {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: McpLogout,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.known(&m.server)?;
        oauth::remove_credentials(&m.server, &self.auth_dir).await?;
        self.restart(ctx.actor_ref(), &[m.server]).await;
        Ok(())
    }
}

impl Message<AddServer> for Mcp {
    type Reply = Result<McpServer, String>;

    async fn handle(
        &mut self,
        m: AddServer,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Result<McpServer, String> {
        if !git::valid_name(&m.name) {
            return Err(format!(
                "invalid server name `{}`: use [a-z0-9][a-z0-9._-]*",
                m.name
            ));
        }
        if !is_entry(&m.entry) {
            return Err("entry must be an object with `command` or `url`".into());
        }
        let Some(spec) = entry(&m.entry, &self.dir) else {
            return Err("entry is disabled or malformed".into());
        };
        let existing = desired(&self.dir).remove(&m.name);
        let adding = existing.is_none();
        let spec = existing.unwrap_or(spec);
        let path = self.dir.join(format!("{}.json", m.name));
        if adding && path.exists() {
            return Err(format!(
                "{} already exists but has no enabled server `{}`; edit it first",
                path.display(),
                m.name
            ));
        }
        if self.state.gates.server_off(&m.name) {
            return Err(format!("`{}` is off in mcp/config.yaml", m.name));
        }
        // 187: an unreadable homes.yaml is the caller's error, before anything is written.
        let homes = match &self.machine {
            Some(_) => Some(load_homes(&self.dir)?),
            None => None,
        };
        if !adding
            && homes.as_ref().is_some_and(|h| {
                !place(
                    h.servers.get(&m.name),
                    self.machine.as_ref(),
                    (self.paired)().as_deref(),
                )
                .runs()
            })
        {
            return Err(format!(
                "`{}` does not run here; change its MCP home before reconnecting",
                m.name
            ));
        }
        // Connect before writing: nothing half-added on hard errors, while a 401
        // OAuth challenge still saves the server so the caller can immediately
        // run `mcp_login` against its recorded challenge.
        let attempt_res = match attempt_with_cache(
            &m.name,
            &spec,
            &self.auth_dir,
            Some(Arc::clone(&self.state.app_cache)),
            self.allow_private_network,
        )
        .await
        {
            Ok(ok) => Ok(ok),
            Err(e)
                if e.downcast_ref::<ClientInitializeError>()
                    .and_then(ClientInitializeError::auth_challenge)
                    .is_some() =>
            {
                Err(e)
            }
            Err(e) => return Err(format!("{}: connect failed: {e:#}", m.name)),
        };
        if adding {
            // Added here, so homed here — before the entry, so no reconcile sees it homeless.
            if let (Some(me), Some(mut homes)) = (&self.machine, homes) {
                homes.servers.insert(
                    m.name.clone(),
                    Home {
                        engine: Some(me.id.clone()),
                        name: Some(me.name.clone()),
                        ..Home::default()
                    },
                );
                write_homes(&self.dir, &homes)?;
                self.state.homes = homes;
            }
            write_json(&path, &m.entry)?;
        }
        record_mcp_suggested_profile(&self.rt.data_dir, &m.name, &m.entry);
        // Keep a healthy connection until its replacement is ready, then drop
        // the old entry so `register` prunes any tools the new server no longer offers.
        self.state.running.remove(&m.name);
        self.state.app_cache.invalidate_server(&m.name);
        self.state.pending.remove(&m.name);
        self.settle(m.name.clone(), spec, attempt_res, ctx.actor_ref());
        register(
            &mut self.state,
            &self.dir,
            &self.auth_dir,
            &self.registry,
            ctx.actor_ref(),
            self.allow_private_network,
        )
        .await;
        self.rt.publish(progress(&self.state)).await;
        // The watcher's reconcile then finds it running with the same spec.
        Ok(self.server(m.name, None, &HashSet::new()))
    }
}

impl Message<TestServer> for Mcp {
    type Reply = Result<McpTestResult, String>;

    async fn handle(
        &mut self,
        m: TestServer,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<McpTestResult, String> {
        if !git::valid_name(&m.name) {
            return Err(format!(
                "invalid server name `{}`: use [a-z0-9][a-z0-9._-]*",
                m.name
            ));
        }
        if !is_entry(&m.entry) {
            return Err("entry must be an object with `command` or `url`".into());
        }
        let Some(spec) = entry(&m.entry, &self.dir) else {
            return Err("entry is disabled or malformed".into());
        };
        match attempt(&m.name, &spec, &self.auth_dir, self.allow_private_network).await {
            Ok((service, remote)) => {
                let mut tools: Vec<String> =
                    remote.into_iter().map(|t| t.name.to_string()).collect();
                tools.sort();
                drop(service);
                Ok(McpTestResult {
                    status: McpTestStatus::Connected,
                    tools,
                    error: None,
                })
            }
            Err(e)
                if e.downcast_ref::<ClientInitializeError>()
                    .and_then(ClientInitializeError::auth_challenge)
                    .is_some() =>
            {
                Ok(McpTestResult {
                    status: McpTestStatus::AuthRequired,
                    tools: Vec::new(),
                    error: None,
                })
            }
            Err(e) => Ok(McpTestResult {
                status: McpTestStatus::Failed,
                tools: Vec::new(),
                error: Some(secrets::redact(&format!("{e:#}")).into_owned()),
            }),
        }
    }
}

impl Message<RemoveServer> for Mcp {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RemoveServer,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let mut homes = load_homes(&self.dir)?;
        // Same order as `desired`, so the file that owns the name is the one edited.
        let hit = json_files(&self.dir).into_iter().find_map(|path| {
            let mut json = read_json(&path)?;
            let edit = remove_entry(&mut json, stem(&path), &m.name)?;
            Some((path, json, edit))
        });
        let Some((path, json, edit)) = hit else {
            return Err(format!("unknown mcp server `{}`", m.name));
        };
        match edit {
            FileEdit::Delete => std::fs::remove_file(&path)
                .map_err(|e| format!("remove {}: {e}", path.display()))?,
            FileEdit::Rewrite => write_json(&path, &json)?,
        }
        if homes.servers.remove(&m.name).is_some() {
            write_homes(&self.dir, &homes)?;
        }
        self.reconcile(ctx.actor_ref()).await;
        Ok(())
    }
}

/// First 60 lines of `README.md` / `README` (any case) in `dir`; empty if none.
#[cfg(not(target_os = "ios"))]
fn readme_head(dir: &Path) -> String {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return String::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| matches!(n.to_ascii_lowercase().as_str(), "readme.md" | "readme"))
        })
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| t.lines().take(60).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}

impl Message<AddRepo> for Mcp {
    type Reply = Result<RepoInfo, String>;

    #[cfg(not(target_os = "ios"))]
    async fn handle(
        &mut self,
        m: AddRepo,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<RepoInfo, String> {
        let name = m.name.unwrap_or_else(|| git::repo_name(&m.url));
        if !git::valid_name(&name) {
            return Err(format!(
                "invalid repo name `{name}`: use [a-z0-9][a-z0-9._-]*"
            ));
        }
        let repos = self.dir.join("repos");
        let path = repos.join(&name);
        if path.exists() {
            return Err(format!("{} already exists", path.display()));
        }
        std::fs::create_dir_all(&repos).map_err(|e| format!("mkdir {}: {e}", repos.display()))?;
        // ponytail: the clone runs inside the actor, so `/mcp` waits for it;
        // move it to a task if a slow network ever makes that felt.
        git::clone(&m.url, &path)
            .await
            .map_err(|e| format!("{e:#}"))?;
        Ok(RepoInfo {
            name,
            readme: readme_head(&path),
            path: path.display().to_string(),
        })
    }

    #[cfg(target_os = "ios")]
    async fn handle(
        &mut self,
        _: AddRepo,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<RepoInfo, String> {
        Err("git MCP repositories are not supported on iOS".to_owned())
    }
}

impl Message<SyncMcp> for Mcp {
    type Reply = Vec<git::SyncResult>;

    async fn handle(
        &mut self,
        _: SyncMcp,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Vec<git::SyncResult> {
        let repos = self.dir.join("repos");
        let results = git::sync_all(&repos).await;
        let updated: Vec<PathBuf> = results
            .iter()
            .filter(|r| r.status == "updated")
            .map(|r| repos.join(&r.name))
            .collect();
        let stale: Vec<String> = self
            .state
            .running
            .iter()
            .filter(|(_, r)| {
                r.spec
                    .cwd()
                    .is_some_and(|c| updated.iter().any(|u| c.starts_with(u)))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if !stale.is_empty() {
            self.restart(ctx.actor_ref(), &stale).await;
        }
        results
    }
}

impl Mcp {
    /// Bring the state in line with the files in `dir`: claim homeless servers
    /// this engine wrote, drop servers whose entry changed, left or no longer
    /// runs here, and start a connect task for every server wanted here that
    /// is not running, connecting or waiting out a backoff. Tasks report back
    /// as [`Settled`], so the actor never waits on a server. Publishes an
    /// [`McpProgress`] when anything moved.
    async fn reconcile(&mut self, me: &ActorRef<Mcp>) {
        if !self.state.migrated {
            self.state.migrated = oauth::migrate_files(&self.auth_dir).await;
        }
        let want = wanted(&self.dir);
        let gates = load_gates(&self.dir.join("config.yaml"));
        sync_mcp_suggested_profiles(&self.rt.data_dir, &self.dir, &gates);
        let mut changed = gates != self.state.gates;
        self.state.gates = gates;
        // An unreadable `homes.yaml` keeps the last good homes and writes nothing.
        let read = match load_homes(&self.dir) {
            Ok(homes) => {
                changed |= homes != self.state.homes;
                self.state.homes = homes;
                self.claim(&want).await
            }
            Err(e) => Err(e),
        };
        changed |= self.note_unreadable(read.err(), me);
        self.tell_homes(&want);

        let machine = self.machine.as_ref();
        let peers = (self.paired)();
        let state = &mut self.state;
        let places: Vec<(String, ServerSpec, Place)> = want
            .into_iter()
            .map(|(name, (_, spec))| {
                let p = place(state.homes.servers.get(&name), machine, peers.as_deref());
                (name, spec, p)
            })
            .collect();
        let adopted: HashSet<String> = places
            .iter()
            .filter(|(_, _, p)| *p == Place::Adopted)
            .map(|(name, _, _)| name.clone())
            .collect();
        for name in adopted.difference(&state.adopted) {
            let home = state.homes.servers.get(name);
            let who = home
                .and_then(|h| h.name.clone().or_else(|| h.engine.clone()))
                .unwrap_or_default();
            tracing::info!("mcp: {name} runs here while its home {who} is not paired");
        }
        state.adopted = adopted;
        let here: BTreeMap<String, ServerSpec> = places
            .into_iter()
            .filter(|(_, _, p)| p.runs())
            .map(|(name, spec, _)| (name, spec))
            .collect();
        let stale: Vec<String> = state
            .running
            .iter()
            .filter(|(name, r)| here.get(*name) != Some(&r.spec) || state.gates.server_off(name))
            .map(|(name, _)| name.clone())
            .collect();
        for name in stale {
            changed = true;
            tracing::info!(server = %name, "mcp server dropped");
            // Removing drops `service`, which ends the child / session.
            state.running.remove(&name);
            state.app_cache.invalidate_server(&name);
        }
        state.errors.retain(|name, _| here.contains_key(name));
        state.login.retain(|name, _| here.contains_key(name));
        // A changed entry retries at once; so does a server that comes back here.
        state
            .retry
            .retain(|name, r| here.get(name) == Some(&r.spec));
        state.said.retain(|name, _| here.contains_key(name));
        let now = tokio::time::Instant::now();
        for (name, spec) in here {
            if state.running.contains_key(&name)
                || state.pending.contains(&name)
                || state.gates.server_off(&name)
                || state.retry.get(&name).is_some_and(|r| r.due > now)
            {
                continue;
            }
            changed = true;
            state.pending.insert(name.clone());
            let me = me.clone();
            let auth_dir = self.auth_dir.clone();
            let app_cache = Arc::clone(&state.app_cache);
            let allow_private_network = self.allow_private_network;
            let task = tokio::spawn({
                let (name, spec) = (name.clone(), spec.clone());
                async move {
                    attempt_with_cache(
                        &name,
                        &spec,
                        &auth_dir,
                        Some(app_cache),
                        allow_private_network,
                    )
                    .await
                }
            });
            tokio::spawn(async move {
                // A panicking connect is a failed one: `pending` never sticks.
                let result = task
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!("connect task failed: {e}")));
                let _ = me.tell(Settled { name, spec, result }).await;
            });
        }
        if changed {
            register(
                &mut self.state,
                &self.dir,
                &self.auth_dir,
                &self.registry,
                me,
                self.allow_private_network,
            )
            .await;
            self.rt.publish(progress(&self.state)).await;
        }
        self.wake();
    }

    /// 187: home every wanted server `homes.yaml` has no home for and whose
    /// file this engine wrote ([`written_here`]); drop this engine's own lines
    /// of servers no file defines at all (disabled or malformed entries keep
    /// theirs; nothing is dropped while a file fails to parse). Writes
    /// `homes.yaml` when anything changed. A peer's file waits for that peer's
    /// claim; a home that is not paired is adopted at runtime only
    /// ([`Place::Adopted`]), never written. No machine: nothing to claim. Err
    /// (nothing written) when the replica cannot be read: an unread row is
    /// never "no row".
    async fn claim(&mut self, want: &BTreeMap<String, (String, ServerSpec)>) -> Result<(), String> {
        let Some(me) = self.machine.clone() else {
            return Ok(());
        };
        let homes = &self.state.homes;
        let homeless: Vec<(&String, &String)> = want
            .iter()
            .filter(|(name, _)| homes.engine(name).is_none())
            .map(|(name, (file, _))| (name, file))
            .collect();
        let mine: Vec<&String> = homes
            .servers
            .iter()
            .filter(|(name, h)| {
                h.engine.as_deref() == Some(me.id.as_str()) && !want.contains_key(*name)
            })
            .map(|(name, _)| name)
            .collect();
        let gone: Vec<&String> = match (mine.is_empty(), defined(&self.dir)) {
            (false, Some(defined)) => mine.into_iter().filter(|n| !defined.contains(*n)).collect(),
            _ => Vec::new(),
        };
        if homeless.is_empty() && gone.is_empty() {
            return Ok(());
        }
        let mut next = homes.clone();
        if !homeless.is_empty() {
            if self.origin.is_none() {
                self.origin = replica::files::stored_origin(&self.dir.with_file_name(replica::DB))
                    .await
                    .map_err(|e| format!("replica.sqlite unreadable: {e:#}"))?;
            }
            let writers = replica::files::writers(&self.dir.with_file_name("mcp.sqlite"), "mcp")
                .await
                .map_err(|e| format!("mcp.sqlite unreadable: {e:#}"))?;
            for (name, file) in &homeless {
                if written_here(writers.get(*file), self.origin.as_ref()) {
                    let h = next.servers.entry((*name).clone()).or_default();
                    h.engine = Some(me.id.clone());
                    h.name = Some(me.name.clone());
                }
            }
        }
        for name in gone {
            next.servers.remove(name);
        }
        if next != self.state.homes {
            write_homes(&self.dir, &next)?;
            self.state.homes = next;
        }
        Ok(())
    }

    /// 187: one line when `homes.yaml` or the replica becomes unreadable (or a
    /// different problem), one when it reads again; while it fails ONE
    /// reconcile is pending, [`RETRY_FIRST`] out (a locked file at boot clears
    /// by itself). True when the problem changed (the UI shows it).
    fn note_unreadable(&mut self, problem: Option<String>, me: &ActorRef<Mcp>) -> bool {
        let changed = self.state.unreadable != problem;
        if changed {
            match &problem {
                Some(e) => {
                    tracing::warn!("mcp homes: {e}; homes kept as they were, nothing claimed")
                }
                None => tracing::info!("mcp homes: readable again"),
            }
            self.state.unreadable.clone_from(&problem);
        }
        let now = tokio::time::Instant::now();
        if problem.is_some() && self.state.unreadable_retry.is_none_or(|at| at <= now) {
            self.state.unreadable_retry = Some(now + RETRY_FIRST);
            let me = me.clone();
            tokio::spawn(async move {
                tokio::time::sleep(RETRY_FIRST).await;
                let _ = me.tell(Reconcile).await;
            });
        }
        changed
    }

    /// One `mcp: <name> home is <machine>` line per server and change.
    fn tell_homes(&mut self, want: &BTreeMap<String, (String, ServerSpec)>) {
        let state = &mut self.state;
        state.told.retain(|name, _| want.contains_key(name));
        for name in want.keys() {
            let text = home_text(state.homes.servers.get(name), self.machine.as_ref());
            if state.told.get(name) != Some(&text) {
                tracing::info!("mcp: {name} home is {text}");
                state.told.insert(name.clone(), text);
            }
        }
    }

    /// Record a settled attempt for a server still wanted here. A failure
    /// backs off ([`backoff`]) and wakes a reconcile when due; a line is
    /// logged only when the server's state changes, never per attempt.
    fn settle(&mut self, name: String, spec: ServerSpec, result: Attempt, me: &ActorRef<Mcp>) {
        let state = &mut self.state;
        let e = match result {
            Ok((service, remote)) => {
                // rmcp keeps which lifecycle won private, so the version alone is
                // logged; one past `NO_INITIALIZE` can only come from discover.
                let protocol = service
                    .peer_info()
                    .map(|i| i.protocol_version.as_str().to_owned())
                    .unwrap_or_default();
                tracing::info!(server = %name, count = remote.len(), %protocol, "mcp server connected");
                state.errors.remove(&name);
                state.login.remove(&name);
                state.retry.remove(&name);
                state.said.insert(name.clone(), "running".to_owned());
                state.app_cache.invalidate_server(&name);

                // Design 246: index app-callable tools and opportunistically prefetch `ui://`
                // view resources for connected, non-Gate::Off servers.
                let mut app_tools = BTreeMap::new();
                let mut prefetch_uris: Vec<String> = Vec::new();
                let server_off = state.gates.server_off(&name);
                for t in &remote {
                    let meta = apps::parse_tool_meta(t);
                    if !server_off
                        && state.gates.for_tool(&name, &t.name) != Some(Gate::Off)
                        && let Some(uri) = &meta.resource_uri
                        && !prefetch_uris.contains(uri)
                    {
                        prefetch_uris.push(uri.clone());
                    }
                    if meta.app_callable {
                        app_tools.insert(t.name.to_string(), meta);
                    }
                }
                if !prefetch_uris.is_empty() {
                    let svc = Arc::clone(&service);
                    let cache = Arc::clone(&state.app_cache);
                    let srv_name = name.clone();
                    tokio::spawn(async move {
                        for uri in prefetch_uris {
                            if cache.get(&srv_name, &uri).is_some() {
                                continue;
                            }
                            match apps::fetch_app_resource(&svc, &uri).await {
                                Ok(res) => {
                                    cache.insert(&srv_name, res);
                                }
                                Err(err) => {
                                    tracing::debug!(
                                        server = %srv_name,
                                        uri = %uri,
                                        error = %err,
                                        "mcp app: opportunistic prefetch skipped"
                                    );
                                }
                            }
                        }
                    });
                }

                state.running.insert(
                    name,
                    Running {
                        spec,
                        service,
                        remote,
                        tools: BTreeMap::new(),
                        app_tools,
                    },
                );
                return;
            }
            Err(e) => e,
        };
        let failures = state
            .retry
            .remove(&name)
            .filter(|r| r.spec == spec)
            .map_or(1, |r| r.failures + 1);
        let delay = backoff(failures);
        let host = self.machine.as_ref().map_or_else(
            || platform::process::hostname().to_owned(),
            |m| m.name.clone(),
        );
        let unavailable = missing_here(&spec, &e, &host);
        let challenge = e
            .downcast_ref::<ClientInitializeError>()
            .and_then(ClientInitializeError::auth_challenge);
        let kind = if let Some(why) = &unavailable {
            format!("unavailable: {why}")
        } else if challenge.is_some() {
            "login".to_owned()
        } else {
            "error".to_owned()
        };
        let new = state.said.get(&name) != Some(&kind);
        if let Some(why) = &unavailable {
            // Not an error any more: the reason is the state.
            state.errors.remove(&name);
            state.login.remove(&name);
            if new {
                tracing::warn!(server = %name, "mcp server not available here: {why}; retrying from {RETRY_FIRST:?}, backing off to {RETRY_CAP:?}");
            } else {
                tracing::debug!(server = %name, failures, "mcp server still not available here: {why}");
            }
        } else if let Some(challenge) = challenge {
            if new {
                tracing::info!(server = %name, "mcp server needs login");
            }
            state.login.insert(name.clone(), challenge.to_owned());
            state.errors.insert(
                name.clone(),
                format!("{name}: login required (/login {name})"),
            );
        } else {
            if new {
                tracing::warn!(server = %name, error = %e, "mcp connect failed; retrying from {RETRY_FIRST:?}, backing off to {RETRY_CAP:?}");
            } else {
                tracing::debug!(server = %name, error = %e, failures, "mcp connect failed again");
            }
            state
                .errors
                .insert(name.clone(), format!("{name}: connect failed: {e:#}"));
        }
        state.said.insert(name.clone(), kind);
        state.retry.insert(
            name,
            Retry {
                spec,
                failures,
                due: tokio::time::Instant::now() + delay,
                unavailable,
            },
        );
        let me = me.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = me.tell(Reconcile).await;
        });
    }

    /// Drop `names` (ending their processes) and unregister their tools, then
    /// reconcile: every dropped server the files still want reconnects, at
    /// once even if it was backing off.
    async fn restart(&mut self, me: &ActorRef<Mcp>, names: &[String]) {
        for name in names {
            tracing::info!(server = %name, "mcp server restarting");
            self.state.retry.remove(name);
            if self.state.running.remove(name).is_some() {
                self.state.app_cache.invalidate_server(name);
                let _ = self.registry.ask(UnregisterMcpServer(name.clone())).await;
            }
        }
        self.reconcile(me).await;
    }
}

impl Message<SetMachine> for Mcp {
    type Reply = ();

    async fn handle(&mut self, m: SetMachine, ctx: &mut Context<Self, Self::Reply>) {
        if self.machine.as_ref() != Some(&m.0) {
            self.machine = Some(m.0);
            self.reconcile(ctx.actor_ref()).await;
        }
    }
}

impl Message<SetMcpHome> for Mcp {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetMcpHome,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.known(&m.server)?;
        let Some(me) = self.machine.clone() else {
            return Err("this engine is in no mesh: every server runs here".into());
        };
        // ponytail: one replicated row, last writer wins — two engines changing
        // homes within a sync window can lose one change; set it again.
        let mut homes = load_homes(&self.dir)?;
        let h = homes.servers.entry(m.server.clone()).or_default();
        match m.action {
            McpHomeAction::RunEverywhere => h.everywhere = true,
            McpHomeAction::OnlyHome => h.everywhere = false,
            McpHomeAction::MoveHere => {
                h.engine = Some(me.id.clone());
                h.name = Some(me.name);
                h.off.retain(|e| *e != me.id);
            }
            McpHomeAction::OffHere if !h.off.contains(&me.id) => h.off.push(me.id),
            McpHomeAction::OffHere => {}
            McpHomeAction::OnHere => h.off.retain(|e| *e != me.id),
        }
        write_homes(&self.dir, &homes)?;
        tracing::info!(server = %m.server, action = ?m.action, "mcp home changed");
        self.reconcile(ctx.actor_ref()).await;
        Ok(())
    }
}

/// `tell` from a connect task: one server's attempt finished.
struct Settled {
    name: String,
    spec: ServerSpec,
    result: Attempt,
}

type Attempt = anyhow::Result<(Service, Vec<rmcp::model::Tool>)>;

impl Message<Settled> for Mcp {
    type Reply = ();

    async fn handle(&mut self, m: Settled, ctx: &mut Context<Self, Self::Reply>) {
        // An explicit add/reconnect may already have superseded this attempt.
        if !self.state.pending.remove(&m.name) {
            self.wake();
            return;
        }
        let wanted = desired(&self.dir).get(&m.name) == Some(&m.spec)
            && !self.state.gates.server_off(&m.name)
            && place(
                self.state.homes.servers.get(&m.name),
                self.machine.as_ref(),
                (self.paired)().as_deref(),
            )
            .runs();
        if !wanted {
            // The entry changed, left or moved away while connecting: `result`
            // is dropped (ending the process) and reconcile starts over if needed.
            self.reconcile(ctx.actor_ref()).await;
            return;
        }
        let connected = m.result.is_ok();
        self.settle(m.name, m.spec, m.result, ctx.actor_ref());
        if connected {
            register(
                &mut self.state,
                &self.dir,
                &self.auth_dir,
                &self.registry,
                ctx.actor_ref(),
                self.allow_private_network,
            )
            .await;
        }
        self.rt.publish(progress(&self.state)).await;
        self.wake();
    }
}

/// `ask` → [`McpProgress`]: the current snapshot, for a UI that attached
/// after the first ones were published.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Progress;

impl Message<Progress> for Mcp {
    type Reply = McpProgress;

    async fn handle(&mut self, _: Progress, _: &mut Context<Self, Self::Reply>) -> McpProgress {
        progress(&self.state)
    }
}

/// Mask every `{{secret:...}}` span in `raw` behind a unique shell-inert
/// sentinel so the shell / env-var pass never sees secret values (or `$` / `` ` ``
/// inside an external `#field` selector) and env/command output cannot inject
/// secret lookups.
///
/// The sentinel starts and ends with `.` (not an identifier character, not a
/// shell metacharacter, and not special inside unquoted heredocs or `${...}`)
/// so an adjacent unbraced `$VAR{{secret:tok}}` terminates `$VAR` cleanly in
/// both POSIX shells and the iOS pure-Rust `expand_env_vars` pass.
fn extract_secret_placeholders(raw: &str) -> (String, String, Vec<String>) {
    let prefix = format!(".__theuth_sec_{}_", uuid::Uuid::new_v4().simple());
    let mut masked = String::with_capacity(raw.len());
    let mut placeholders = Vec::new();
    let mut rest = raw;
    let open = "{{secret:";
    while let Some(rel_start) = rest.find(open) {
        masked.push_str(&rest[..rel_start]);
        let after_start = &rest[rel_start..];
        let body_start = open.len();
        let end = after_start[body_start..].find("}}").and_then(|rel_end| {
            let inner = &after_start[body_start..body_start + rel_end];
            if inner.is_empty() || inner.contains('\n') || inner.contains("{{") {
                None
            } else {
                Some(body_start + rel_end + "}}".len())
            }
        });
        if let Some(len) = end {
            let idx = placeholders.len();
            placeholders.push(after_start[..len].to_owned());
            masked.push_str(&prefix);
            masked.push_str(&idx.to_string());
            masked.push_str("__.");
            rest = &after_start[len..];
        } else {
            masked.push_str(open);
            rest = &after_start[body_start..];
        }
    }
    masked.push_str(rest);
    (masked, prefix, placeholders)
}

/// Replace each `{prefix}{idx}__.` sentinel in `text` with `values[idx]` in one
/// forward pass so substituted secret values are never rescanned.
fn splice_sentinels(text: &str, prefix: &str, values: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(prefix) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + prefix.len()..];
        if let Some(end) = after.find("__.")
            && let Ok(idx) = after[..end].parse::<usize>()
            && let Some(val) = values.get(idx)
        {
            out.push_str(val);
            rest = &after[end + 3..];
        } else {
            out.push_str(prefix);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Resolve and expand a batch of extracted `{{secret:...}}` placeholders
/// (vault and external MCP references, 37 §3.4 / 221 §3.3).
async fn expand_secret_placeholders(placeholders: Vec<String>) -> anyhow::Result<Vec<String>> {
    let mut v = serde_json::Value::Array(
        placeholders
            .into_iter()
            .map(serde_json::Value::String)
            .collect(),
    );
    let fetched = crate::secrets::resolve_external_mcp(&v)
        .await
        .map_err(anyhow::Error::msg)?;
    crate::secrets::expand_with(&mut v, &fetched).map_err(anyhow::Error::msg)?;
    let serde_json::Value::Array(arr) = v else {
        unreachable!("array stays array");
    };
    Ok(arr
        .into_iter()
        .map(|item| match item {
            serde_json::Value::String(s) => s,
            other => other.to_string(),
        })
        .collect())
}

/// Run `shell_pass` first on `raw` with `{{secret:...}}` placeholders masked
/// behind sentinels, then resolve and splice secret values last so secrets are
/// never seen by shell or env-var expansion.
async fn expand_with_pass<F, Fut>(raw: &str, shell_pass: F) -> anyhow::Result<String>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<String>>,
{
    if !raw.contains("{{secret:") {
        return shell_pass(raw.to_owned()).await;
    }
    let (masked, prefix, placeholders) = extract_secret_placeholders(raw);
    if placeholders.is_empty() {
        return shell_pass(raw.to_owned()).await;
    }
    let expanded_masked = shell_pass(masked).await?;
    let mut used = vec![false; placeholders.len()];
    let mut scan = expanded_masked.as_str();
    while let Some(pos) = scan.find(&prefix) {
        let after = &scan[pos + prefix.len()..];
        if let Some(end) = after.find("__.")
            && let Ok(idx) = after[..end].parse::<usize>()
            && let Some(slot) = used.get_mut(idx)
        {
            *slot = true;
            scan = &after[end + 3..];
        } else {
            scan = after;
        }
    }
    let active_indices: Vec<usize> = used
        .iter()
        .enumerate()
        .filter_map(|(i, &u)| u.then_some(i))
        .collect();
    if active_indices.is_empty() {
        return Ok(expanded_masked);
    }
    let active_placeholders: Vec<String> = active_indices
        .iter()
        .map(|&i| placeholders[i].clone())
        .collect();
    let resolved = expand_secret_placeholders(active_placeholders).await?;
    let mut values = vec![String::new(); placeholders.len()];
    for (idx, val) in active_indices.into_iter().zip(resolved) {
        values[idx] = val;
    }
    Ok(splice_sentinels(&expanded_masked, &prefix, &values))
}

#[cfg(not(target_os = "ios"))]
async fn expand_shell(s: String, raw: &str) -> anyhow::Result<String> {
    if !s.contains('$') && !s.contains('`') {
        return Ok(s);
    }
    // ponytail: `ShellKind::Brush` (Windows) is 58 §11 step 3 — brush runs the
    // heredoc in-process there; until then the string is kept as written.
    let Some(mut cmd) =
        platform::shell().command(&format!("cat <<__theuth_mcp__\n{s}\n__theuth_mcp__"), false)
    else {
        tracing::warn!(value = %raw, "mcp expansion: no login shell on this platform; value kept as written");
        return Ok(s);
    };
    let out = cmd.output().await?;
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() || !err.trim().is_empty() {
        // `raw`, not `s`: the log line carries only the config text.
        tracing::warn!(value = %raw, status = %out.status, "mcp expansion: {}", err.trim());
    }
    let mut text = String::from_utf8(out.stdout)?;
    text.pop(); // the heredoc's own trailing newline
    Ok(text)
}

#[cfg(any(target_os = "ios", test))]
async fn expand_ios(raw: &str) -> anyhow::Result<String> {
    expand_with_pass(raw, |s| {
        let raw = raw.to_owned();
        async move {
            if s.contains("$(") || s.contains('`') {
                tracing::warn!(
                    value = %raw,
                    "mcp expansion: shell command substitution is not supported on iOS"
                );
            }
            if !s.contains('$') {
                return Ok(s);
            }
            Ok(expand_env_vars(&s))
        }
    })
    .await
}

/// Expand `$VAR`, `${VAR:-x}`, `$(cmd)` and backticks with [`platform::shell`]
/// (the login shell, else `/bin/sh`; or [`expand_env_vars`] on iOS), then
/// substitute `{{secret:NAME}}` and external `{{secret:aws/…}}` /
/// `{{secret:bw/…}}` placeholders (37 §3.4, 221 §3.3; an unknown name or
/// disallowed external reference is an error), so a file can say
/// `"GITHUB_PERSONAL_ACCESS_TOKEN=$(gh auth token)"` or `"${GRAFANA_TOKEN}"`,
/// or `"Authorization": "Bearer {{secret:grafana}}"` and store nothing.
/// The shell pass runs with placeholders masked so secret values never touch
/// the shell (no `$VAR`/`$(cmd)`/backtick/heredoc injection or corruption) and
/// env/command outputs cannot inject secret lookups. Quotes stay literal,
/// `\$` is a literal dollar, and the shell's own parser handles nesting. A
/// `$`-free string is returned without spawning a shell; a failed substitution
/// is a warning and empty (POSIX), the server's own auth error names the
/// consequence.
pub async fn expand(raw: &str) -> anyhow::Result<String> {
    #[cfg(target_os = "ios")]
    {
        expand_ios(raw).await
    }
    #[cfg(not(target_os = "ios"))]
    {
        expand_with_pass(raw, |masked| expand_shell(masked, raw)).await
    }
}

/// Pure-Rust `$VAR` / `${VAR}` / `${VAR:-default}` / `${VAR-default}` expansion
/// from [`std::env::var`] (used on iOS, where spawning a shell is forbidden).
#[cfg(any(target_os = "ios", test))]
fn expand_env_vars(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i] != b'\\' && bytes[i] != b'$' {
            i += 1;
        }
        if i > start {
            out.push_str(&s[start..i]);
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'\\' {
            if i + 1 < bytes.len() && matches!(bytes[i + 1], b'$' | b'\\') {
                out.push(bytes[i + 1] as char);
                i += 2;
            } else {
                out.push('\\');
                i += 1;
            }
            continue;
        }
        // bytes[i] == b'$'
        if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            let mut depth = 1usize;
            let mut j = i + 2;
            while j < bytes.len() && depth > 0 {
                if bytes[j] == b'$' && j + 1 < bytes.len() && bytes[j + 1] == b'{' {
                    depth += 1;
                    j += 2;
                    continue;
                }
                if bytes[j] == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            if depth == 0 {
                let inner = &s[i + 2..j];
                let name_end = inner
                    .as_bytes()
                    .iter()
                    .enumerate()
                    .take_while(|&(idx, &b)| {
                        if idx == 0 {
                            b.is_ascii_alphabetic() || b == b'_'
                        } else {
                            b.is_ascii_alphanumeric() || b == b'_'
                        }
                    })
                    .count();
                let (name, rest) = inner.split_at(name_end);
                if name.is_empty() {
                    out.push_str(&s[i..=j]);
                } else if rest.is_empty() {
                    out.push_str(&std::env::var(name).unwrap_or_default());
                } else if let Some(default) = rest.strip_prefix(":-") {
                    match std::env::var(name) {
                        Ok(v) if !v.is_empty() => out.push_str(&v),
                        _ => out.push_str(&expand_env_vars(default)),
                    }
                } else if let Some(default) = rest.strip_prefix('-') {
                    match std::env::var(name) {
                        Ok(v) => out.push_str(&v),
                        Err(_) => out.push_str(&expand_env_vars(default)),
                    }
                } else {
                    out.push_str(&s[i..=j]);
                }
                i = j + 1;
                continue;
            }
        } else if i + 1 < bytes.len()
            && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
        {
            let mut end = i + 2;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let name = &s[i + 1..end];
            out.push_str(&std::env::var(name).unwrap_or_default());
            i = end;
            continue;
        }
        out.push('$');
        i += 1;
    }
    out
}

/// [`expand`] over every value of an env or header map; keys are kept as written.
pub async fn expand_map(m: &BTreeMap<String, String>) -> anyhow::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (k, v) in m {
        out.insert(k.clone(), expand(v).await?);
    }
    Ok(out)
}

/// HTTP servers run the newest protocol both sides speak (175): `server/discover`
/// offering every version rmcp knows, newest first, and for a server that
/// reports itself legacy the `initialize` handshake at the newest version that
/// still has one (never [`ProtocolVersion::LATEST`], which a legacy server
/// downgrades and then rejects the session for).
fn http_lifecycle() -> ClientLifecycleMode {
    ClientLifecycleMode::Auto {
        preferred_versions: ProtocolVersion::KNOWN_VERSIONS
            .iter()
            .rev()
            .cloned()
            .collect(),
        legacy_version: Some(ProtocolVersion::LATEST_WITH_INITIALIZE),
    }
}

/// `auth_dir` holds the server's OAuth tokens, `<auth_dir>/<name>.json`.
/// Strings from the file go through [`expand`] here, at connect, so a
/// `$(gh auth token)` runs once per connection and not on every reconcile.
#[cfg(test)]
async fn connect(name: &str, spec: &ServerSpec, auth_dir: &Path) -> anyhow::Result<Service> {
    connect_with_cache(name, spec, auth_dir, None, true).await
}

async fn connect_with_cache(
    name: &str,
    spec: &ServerSpec,
    auth_dir: &Path,
    app_cache: Option<Arc<apps::McpAppResourceCache>>,
    default_allow_private: bool,
) -> anyhow::Result<Service> {
    // 254 P1: the server, its `$VAR`s and `$(cmd)`s run in the user's login environment: wait for it.
    platform::env::login_env_ready().await;
    let handler = client::McpClientHandler::with_app_cache(name.to_owned(), app_cache);
    let service = match &spec.transport {
        #[cfg(not(target_os = "ios"))]
        Transport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            let mut cmd = tokio::process::Command::new(expand(command).await?);
            for a in args {
                cmd.arg(expand(a).await?);
            }
            cmd.envs(expand_map(env).await?);
            if let Some(cwd) = cwd {
                cmd.current_dir(cwd);
            }
            platform::process::hide_console(cmd.as_std_mut());
            // The child must not touch our terminal: an inherited tty on stderr
            // leaks its banners into the TUI and node resets termios when it dies.
            let (transport, stderr) = TokioChildProcess::builder(cmd)
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            if let Some(stderr) = stderr {
                let server = name.to_owned();
                tokio::spawn(async move {
                    use tokio::io::AsyncBufReadExt;
                    let mut lines = tokio::io::BufReader::new(stderr).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        tracing::info!(server = %server, "mcp stderr: {line}");
                    }
                });
            }
            handler.serve(transport).await?
        }
        #[cfg(target_os = "ios")]
        Transport::Stdio { .. } => {
            anyhow::bail!(
                "stdio MCP servers are not supported on iOS; use a remote HTTP MCP server"
            );
        }
        Transport::Http {
            url,
            headers,
            allow_private_network,
            ..
        } => {
            let url = expand(url).await?;
            let headers = &expand_map(headers).await?;
            let mut custom = HashMap::new();
            for (k, v) in headers {
                custom.insert(k.parse()?, v.parse()?);
            }
            let cfg =
                StreamableHttpClientTransportConfig::with_uri(url.as_str()).custom_headers(custom);
            if headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("authorization"))
            {
                // The user does auth by hand; leave them alone.
                handler
                    .serve_with_lifecycle(
                        StreamableHttpClientTransport::from_config(cfg),
                        http_lifecycle(),
                    )
                    .await?
            } else {
                let http = reqwest::Client::new();
                let allow_private = allow_private_network.unwrap_or(default_allow_private);
                let mut manager =
                    oauth::authorization_manager(url.as_str(), allow_private, None).await?;
                manager.set_credential_store(oauth::McpCredStore::runtime(
                    name.to_owned(),
                    auth_dir.join(format!("{name}.json")),
                ));
                // Discovery only when tokens exist; without them the request
                // goes out plain and a 401 lands in `settle` as `login required`.
                manager.initialize_from_store().await?;
                handler
                    .serve_with_lifecycle(
                        StreamableHttpClientTransport::with_client(
                            AuthClient::new(http, manager),
                            cfg,
                        ),
                        http_lifecycle(),
                    )
                    .await?
            }
        }
    };
    Ok(Arc::new(service))
}

/// Connect a per-environment MCP instance with `overlay` env overrides and
/// (when `overlay.guarded`) wrapped via [`crate::spawn_wrap::SpawnWrap::wrap_command`]
/// (232 §6–7). Never silently runs unguarded.
async fn connect_with_overlay(
    name: &str,
    spec: &ServerSpec,
    auth_dir: &Path,
    overlay: &crate::spawn_wrap::SessionOverlay,
    session: runtime::SessionId,
    default_allow_private: bool,
) -> anyhow::Result<(Service, Option<PathBuf>)> {
    // 254 P1: the server, its `$VAR`s and `$(cmd)`s run in the user's login environment: wait for it.
    platform::env::login_env_ready().await;
    // 232 (owner decision 2026-12-04): inject ONLY the credentials of environment(s) that list
    // this MCP server, plus their per-server `mcp.env` overrides.
    let overlay_env = overlay.resolve_env_for_mcp_server(name);
    let requested_envs = overlay.envs_for_mcp_server(name);
    match &spec.transport {
        #[cfg(not(target_os = "ios"))]
        Transport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            let expanded_cmd = expand(command).await?;
            let mut expanded_args = Vec::with_capacity(args.len());
            for a in args {
                expanded_args.push(expand(a).await?);
            }
            let mut merged_env = expand_map(env).await?;
            for (k, v) in overlay_env {
                merged_env.insert(k, v);
            }
            let effective_cwd = cwd
                .clone()
                .or_else(|| crate::seat::seat_of(session).cwd)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let (program, final_args, final_env, policy_file) = if overlay.guarded {
                let Some(wrap) = crate::spawn_wrap::spawn_wrap() else {
                    anyhow::bail!(
                        "environment requires guard: sandboxed, but no guard runtime (SpawnWrap) is installed"
                    );
                };
                let wrapped = wrap
                    .wrap_command(crate::spawn_wrap::SpawnSpec {
                        session,
                        program: PathBuf::from(expanded_cmd),
                        args: expanded_args,
                        cwd: effective_cwd.clone(),
                        env: merged_env,
                        is_pty: false,
                        requested_envs,
                    })
                    .await?;
                (
                    wrapped.program,
                    wrapped.args,
                    wrapped.env,
                    wrapped.policy_file,
                )
            } else {
                (PathBuf::from(expanded_cmd), expanded_args, merged_env, None)
            };
            let mut cmd = tokio::process::Command::new(program);
            cmd.args(final_args);
            cmd.envs(final_env);
            if let Some(cwd) = cwd {
                cmd.current_dir(cwd);
            }
            platform::process::hide_console(cmd.as_std_mut());
            let (transport, stderr) = match TokioChildProcess::builder(cmd)
                .stderr(std::process::Stdio::piped())
                .spawn()
            {
                Ok(pair) => pair,
                Err(e) => {
                    if let Some(p) = policy_file {
                        let _ = std::fs::remove_file(p);
                    }
                    return Err(e.into());
                }
            };
            if let Some(stderr) = stderr {
                let server = name.to_owned();
                tokio::spawn(async move {
                    use tokio::io::AsyncBufReadExt;
                    let mut lines = tokio::io::BufReader::new(stderr).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        tracing::info!(server = %server, "mcp env stderr: {line}");
                    }
                });
            }
            let service = client::McpClientHandler::new(name.to_owned())
                .serve(transport)
                .await?;
            Ok((Arc::new(service), policy_file))
        }
        #[cfg(target_os = "ios")]
        Transport::Stdio { .. } => {
            anyhow::bail!(
                "stdio MCP servers are not supported on iOS; use a remote HTTP MCP server"
            );
        }
        Transport::Http {
            url,
            headers,
            allow_private_network,
            ..
        } => {
            // Substitute `{{env_file:...}}` and `${VAR}` / `$VAR` from the session's overlay
            // before standard expansion, then verify the URL host against `overlay`'s fence and
            // host rules and route/validate redirects and resolved IPs (232 §17.1 H2/H3).
            let pre_url = substitute_overlay_vars(url, &overlay_env, overlay.config_dir.as_deref());
            let expanded_url = expand(&pre_url).await?;
            if let Err(msg) = crate::guard_gate::check_url_for_overlay(overlay, &expanded_url) {
                anyhow::bail!("MCP server `{name}`: {msg}");
            }
            let mut expanded_headers = BTreeMap::new();
            for (k, v) in headers {
                let pre = substitute_overlay_vars(v, &overlay_env, overlay.config_dir.as_deref());
                expanded_headers.insert(k.clone(), expand(&pre).await?);
            }
            let mut custom = HashMap::new();
            for (k, v) in &expanded_headers {
                custom.insert(k.parse()?, v.parse()?);
            }
            let cfg = StreamableHttpClientTransportConfig::with_uri(expanded_url.as_str())
                .custom_headers(custom);
            let http = crate::guard_gate::guarded_http_client(session, overlay)?;
            let handler = client::McpClientHandler::new(name.to_owned());
            let service = if expanded_headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("authorization"))
            {
                handler
                    .serve_with_lifecycle(
                        StreamableHttpClientTransport::with_client(http, cfg),
                        http_lifecycle(),
                    )
                    .await?
            } else {
                let allow_private = allow_private_network.unwrap_or(default_allow_private);
                let mut manager = oauth::authorization_manager(
                    expanded_url.as_str(),
                    allow_private,
                    Some((session, overlay)),
                )
                .await?;
                manager.set_credential_store(oauth::McpCredStore::runtime(
                    name.to_owned(),
                    auth_dir.join(format!("{name}.json")),
                ));
                manager.initialize_from_store().await?;
                handler
                    .serve_with_lifecycle(
                        StreamableHttpClientTransport::with_client(
                            AuthClient::new(http, manager),
                            cfg,
                        ),
                        http_lifecycle(),
                    )
                    .await?
            };
            Ok((Arc::new(service), None))
        }
    }
}

/// Replace `{{env_file:<filename>}}` and `$VAR` / `${VAR}` occurrences found in `overlay_env`
/// before falling back to [`expand`].
fn substitute_overlay_vars(
    input: &str,
    overlay_env: &BTreeMap<String, String>,
    config_dir: Option<&Path>,
) -> String {
    let mut s = match config_dir {
        Some(dir) => crate::spawn_wrap::expand_env_file_placeholders(input, dir),
        None => input.to_owned(),
    };
    if !s.contains('$') || overlay_env.is_empty() {
        return s;
    }
    // Replace `${KEY}` first, then `$KEY` (longest keys first to avoid prefix collisions).
    let mut keys: Vec<&String> = overlay_env.keys().collect();
    keys.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    for key in &keys {
        if let Some(val) = overlay_env.get(*key) {
            let braced = format!("${{{key}}}");
            if s.contains(&braced) {
                s = s.replace(&braced, val);
            }
        }
    }
    for key in &keys {
        if let Some(val) = overlay_env.get(*key) {
            let bare = format!("${key}");
            if s.contains(&bare) {
                let mut out = String::with_capacity(s.len());
                let mut rest = s.as_str();
                while let Some(idx) = rest.find(&bare) {
                    out.push_str(&rest[..idx]);
                    let after = &rest[idx + bare.len()..];
                    let boundary = after
                        .as_bytes()
                        .first()
                        .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'));
                    if boundary {
                        out.push_str(val);
                    } else {
                        out.push_str(&bare);
                    }
                    rest = after;
                }
                out.push_str(rest);
                s = out;
            }
        }
    }
    s
}

/// The `*.json` files directly in `dir`, sorted by path. Non-recursive on
/// purpose: `repos/` (git clones, full of package manifests) is never scanned,
/// and `config.yaml` / `*.json.tmp` fall out of the extension test.
fn json_files(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "json"))
                .collect()
        })
        .unwrap_or_default();
    paths.sort();
    paths
}

/// Parse one file; unreadable or invalid → warn + `None`.
fn read_json(path: &Path) -> Option<Value> {
    std::fs::read_to_string(path)
        .map_err(anyhow::Error::from)
        .and_then(|t| Ok(serde_json::from_str(&t)?))
        .map_err(|e| tracing::warn!(file = %path.display(), error = %e, "mcp file skipped"))
        .ok()
}

fn stem(path: &Path) -> &str {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
}

/// Every server the files want; first server name wins.
fn desired(dir: &Path) -> BTreeMap<String, ServerSpec> {
    wanted(dir)
        .into_iter()
        .map(|(name, (_, spec))| (name, spec))
        .collect()
}

/// Parse an optional `suggested_profile` object from a single MCP JSON server entry.
fn extract_suggested_profile(server: &str, v: &Value) -> Option<crate::profiles::Profile> {
    let raw = v.get("suggested_profile")?;
    if raw.is_null() {
        return None;
    }
    let parsed: crate::profiles::Profile = match serde_json::from_value(raw.clone()) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(
                server = %server,
                error = %e,
                "mcp entry: invalid suggested_profile; ignoring"
            );
            return None;
        }
    };
    let source = format!("mcp:{server}");
    match crate::profiles::normalize_suggested_profile(&source, parsed) {
        Ok(norm) => Some(norm),
        Err(e) => {
            tracing::warn!(
                server = %server,
                error = %e,
                "mcp entry: invalid suggested_profile; ignoring"
            );
            None
        }
    }
}

/// Record a single MCP JSON entry's `suggested_profile` (if present) as a pending offer.
fn record_mcp_suggested_profile(data_dir: &Path, server: &str, entry_json: &Value) {
    let Some(suggested) = extract_suggested_profile(server, entry_json) else {
        return;
    };
    let source = format!("mcp:{server}");
    match crate::profiles::record_profile_offer(data_dir, &source, suggested) {
        Ok(crate::profiles::OfferRecordOutcome::Created(offer)) => {
            tracing::info!(
                server = %server,
                offer_id = %offer.id,
                profile = %offer.profile.name,
                "recorded pending profile offer from MCP server"
            );
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(
                server = %server,
                error = %e,
                "failed to record suggested_profile offer from MCP server"
            );
        }
    }
}

/// Scan `<data_dir>/mcp/*.json` and `<data_dir>/mcp/config.yaml` for `suggested_profile`
/// entries and record each as a pending offer (deduped by source+content; never applied
/// silently). `mcp/config.yaml` overrides `mcp/*.json` if both name the same server.
fn sync_mcp_suggested_profiles(data_dir: &Path, mcp_dir: &Path, gates: &Gates) {
    let mut by_server: BTreeMap<String, crate::profiles::Profile> = BTreeMap::new();
    for path in json_files(mcp_dir) {
        let Some(json) = read_json(&path) else {
            continue;
        };
        let file_stem = stem(&path);
        if is_entry(&json) {
            if !file_stem.starts_with(PLUGIN_SERVER_PREFIX)
                && let Some(p) = extract_suggested_profile(file_stem, &json)
            {
                by_server.entry(file_stem.to_owned()).or_insert(p);
            }
            continue;
        }
        let Some(root) = json.as_object() else {
            continue;
        };
        for (k, v) in root {
            if is_entry(v) {
                if !k.starts_with(PLUGIN_SERVER_PREFIX)
                    && let Some(p) = extract_suggested_profile(k, v)
                {
                    by_server.entry(k.clone()).or_insert(p);
                }
            } else if let Some(wrapper) = v.as_object() {
                for (k2, v2) in wrapper {
                    if is_entry(v2)
                        && !k2.starts_with(PLUGIN_SERVER_PREFIX)
                        && let Some(p) = extract_suggested_profile(k2, v2)
                    {
                        by_server.entry(k2.clone()).or_insert(p);
                    }
                }
            }
        }
    }
    for (server, gate) in &gates.servers {
        if server.starts_with(PLUGIN_SERVER_PREFIX) {
            continue;
        }
        if let Some(raw_suggested) = &gate.suggested_profile {
            if raw_suggested.is_null() {
                continue;
            }
            let parsed: crate::profiles::Profile =
                match serde_yaml::from_value(raw_suggested.clone()) {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!(
                            server = %server,
                            error = %e,
                            "mcp/config.yaml: invalid suggested_profile; ignoring"
                        );
                        continue;
                    }
                };
            let source = format!("mcp:{server}");
            match crate::profiles::normalize_suggested_profile(&source, parsed) {
                Ok(norm) => {
                    by_server.insert(server.clone(), norm);
                }
                Err(e) => {
                    tracing::warn!(
                        server = %server,
                        error = %e,
                        "mcp/config.yaml: invalid suggested_profile; ignoring"
                    );
                }
            }
        }
    }
    for (server, suggested) in by_server {
        let source = format!("mcp:{server}");
        match crate::profiles::record_profile_offer(data_dir, &source, suggested) {
            Ok(crate::profiles::OfferRecordOutcome::Created(offer)) => {
                tracing::info!(
                    server = %server,
                    offer_id = %offer.id,
                    profile = %offer.profile.name,
                    "recorded pending profile offer from MCP config"
                );
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(
                    server = %server,
                    error = %e,
                    "failed to record suggested_profile offer from MCP config"
                );
            }
        }
    }
}

/// Public helper to scan `<data_dir>/mcp/` (`*.json` + `config.yaml`) and record any
/// `suggested_profile` entries as pending offers.
pub fn scan_mcp_suggested_profiles(data_dir: &Path) {
    let mcp_dir = data_dir.join("mcp");
    let gates = load_gates(&mcp_dir.join("config.yaml"));
    sync_mcp_suggested_profiles(data_dir, &mcp_dir, &gates);
}

/// [`desired`] with the name of the file each server comes from.
fn wanted(dir: &Path) -> BTreeMap<String, (String, ServerSpec)> {
    let mut out = BTreeMap::new();
    let mut owner: HashMap<String, PathBuf> = HashMap::new();
    for path in json_files(dir) {
        let Some(json) = read_json(&path) else {
            continue;
        };
        let file = path
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or_default()
            .to_owned();
        for (name, spec) in parse_file(stem(&path), &json, dir) {
            if name.starts_with(PLUGIN_SERVER_PREFIX) {
                tracing::warn!(
                    server = %name, file = %path.display(),
                    "mcp server names starting with `plugin.` are reserved for external plugins (216); entry skipped"
                );
                continue;
            }
            if let Some(first) = owner.get(&name) {
                tracing::warn!(
                    server = %name, kept = %first.display(), ignored = %path.display(),
                    "duplicate mcp server name"
                );
                continue;
            }
            owner.insert(name.clone(), path.clone());
            out.insert(name, (file.clone(), spec));
        }
    }
    out
}

/// 187: every server name any file defines, disabled or malformed entries
/// too (the shapes of [`parse_file`]); `None` when a file does not parse.
fn defined(dir: &Path) -> Option<HashSet<String>> {
    let mut out = HashSet::new();
    for path in json_files(dir) {
        let json = read_json(&path)?;
        if is_entry(&json) {
            out.insert(stem(&path).to_owned());
            continue;
        }
        for (k, v) in json.as_object().into_iter().flatten() {
            if is_entry(v) {
                out.insert(k.clone());
            } else if let Some(wrapper) = v.as_object() {
                out.extend(
                    wrapper
                        .iter()
                        .filter(|(_, v2)| is_entry(v2))
                        .map(|(k2, _)| k2.clone()),
                );
            }
        }
    }
    Some(out)
}

/// Progress snapshot of `state`.
fn progress(state: &State) -> McpProgress {
    let sorted = |it: Vec<String>| {
        let mut v = it;
        v.sort();
        v
    };
    McpProgress {
        connecting: sorted(state.pending.iter().cloned().collect()),
        connected: sorted(state.running.keys().cloned().collect()),
        failed: sorted(state.errors.keys().cloned().collect()),
        homes_problem: state.unreadable.clone(),
    }
}

/// Connect and list tools, bounded by [`CONNECT_TIMEOUT`].
async fn attempt(
    name: &str,
    spec: &ServerSpec,
    auth_dir: &Path,
    allow_private_network: bool,
) -> Attempt {
    attempt_with_cache(name, spec, auth_dir, None, allow_private_network).await
}

/// A boxed future, not an `async fn`: an `async fn` body (and everything it awaits) is compiled
/// again in every crate that polls it; through this box other crates share one compiled copy.
fn attempt_with_cache<'a>(
    name: &'a str,
    spec: &'a ServerSpec,
    auth_dir: &'a Path,
    app_cache: Option<Arc<apps::McpAppResourceCache>>,
    allow_private_network: bool,
) -> BoxFuture<'a, Attempt> {
    Box::pin(async move {
        tokio::time::timeout(CONNECT_TIMEOUT, async {
            let service =
                connect_with_cache(name, spec, auth_dir, app_cache, allow_private_network).await?;
            let remote = service.list_all_tools().await?;
            anyhow::Ok((service, remote))
        })
        .await
        .map_err(|_| anyhow::anyhow!("no response within {CONNECT_TIMEOUT:?}"))
        .and_then(|r| r)
    })
}

/// Effective risk of remote tool `t` on `server`: its gate line (tool → server)
/// when that names a risk, else its annotations.
fn risk_of(gates: &Gates, server: &str, t: &rmcp::model::Tool) -> Risk {
    gates
        .for_tool(server, &t.name)
        .and_then(Gate::risk)
        .unwrap_or_else(|| annotated(t))
}

/// Recompute every registration against the registry's live non-MCP tool set,
/// then diff against what is registered so nothing flickers. A tool name
/// offered by more than one running server, or by any non-MCP (native/plugin)
/// tool, registers as `<server>__<name>` for every server offering it, so each
/// server keeps its own slot and never shadows a native tool (01 §1.4).
async fn register(
    state: &mut State,
    dir: &Path,
    auth_dir: &Path,
    registry: &ActorRef<ToolRegistry>,
    me: &ActorRef<Mcp>,
    allow_private_network: bool,
) {
    if !state.attached {
        let _ = registry.ask(AttachMcp(me.downgrade())).await;
        state.attached = true;
    }
    if let Ok(live) = registry.ask(NonMcpToolNames).await {
        state.natives = live;
    }
    let offered = |server: &str, t: &rmcp::model::Tool| {
        if state.gates.for_tool(server, &t.name) == Some(Gate::Off) {
            return false;
        }
        let meta = apps::parse_tool_meta(t);
        meta.model_visible || meta.app_callable
    };
    let mut count: HashMap<&str, usize> = HashMap::new();
    for (server, r) in &state.running {
        for t in r.remote.iter().filter(|t| offered(server, t)) {
            *count.entry(&t.name).or_default() += 1;
        }
    }
    let mut taken: HashMap<String, String> = HashMap::new();
    let mut regs: Vec<(String, McpTool)> = Vec::new();
    let mut names: Vec<&String> = state.running.keys().collect();
    names.sort();
    for server in names {
        let r = &state.running[server];
        for t in r.remote.iter().filter(|t| offered(server, t)) {
            let remote = t.name.to_string();
            // ponytail: the prefix follows the *running* set, so a session hide on
            // `a__x` is lost when `b` goes off and `x` re-registers bare; key hides
            // by (server, remote name) if that bites.
            let name = if state.natives.contains(&remote) || count[remote.as_str()] > 1 {
                format!("{server}__{remote}")
            } else {
                remote.clone()
            };
            if state.natives.contains(&name) {
                tracing::warn!("mcp tool {name} from {server} hidden: clashes with native tool");
                continue;
            }
            if let Some(owner) = taken.get(&name) {
                tracing::warn!("mcp tool {name} from {server} hidden: clashes with {owner}");
                continue;
            }
            taken.insert(name.clone(), server.clone());
            let app_meta = r
                .app_tools
                .get(&remote)
                .cloned()
                .unwrap_or_else(|| apps::parse_tool_meta(t));
            regs.push((
                server.clone(),
                McpTool {
                    spec: ToolSpec {
                        name,
                        description: t.description.as_deref().unwrap_or_default().to_owned(),
                        schema: Value::Object((*t.input_schema).clone()),
                        risk: risk_of(&state.gates, server, t),
                        direct: false,
                        returns: "Any".to_owned(),
                    },
                    server: server.clone(),
                    remote_name: remote,
                    service: Arc::clone(&r.service),
                    timeouts: client::CallTimeouts::for_server(r.spec.timeout),
                    source: ToolSource::Mcp {
                        server: server.clone(),
                        entry: r.spec.entry(dir),
                    },
                    origin: r.spec.origin(server),
                    images: dir.join("images"),
                    media: dir.join("media"),
                    server_name: server.clone(),
                    server_spec: r.spec.clone(),
                    auth_dir: auth_dir.to_path_buf(),
                    allow_private_network,
                    env_pool: Arc::clone(&state.env_pool),
                    app_meta,
                    app_cache: Arc::clone(&state.app_cache),
                },
            ));
        }
    }
    for r in state.running.values_mut() {
        r.tools.clear();
    }
    let keep: HashSet<String> = taken.keys().cloned().collect();
    let _ = registry.ask(PruneMcpTools(keep)).await;
    for (server, tool) in regs {
        let (remote, name) = (tool.remote_name.clone(), tool.spec.name.clone());
        let _ = registry.ask(RegisterTool(Arc::new(tool))).await;
        if let Some(r) = state.running.get_mut(&server) {
            r.tools.insert(remote, name);
        }
    }
}

/// Read `web.allow_private_network` from `rt.config` (default `true`, design doc 16 §5).
fn web_allow_private_network(rt: &Runtime) -> bool {
    rt.config
        .extract_inner::<bool>("web.allow_private_network")
        .unwrap_or(true)
}

/// Register the MCP source tools (natives, so they win clashes), spawn the
/// [`Mcp`] actor, kick off the first reconcile of `<data_dir>/mcp` without
/// waiting for it (servers connect in the background and report through
/// [`McpProgress`]), then watch the directory. `policy` is `tools.policy`,
/// for [`McpToolInfo::action`].
pub async fn start(
    rt: &Runtime,
    registry: ActorRef<ToolRegistry>,
    policy: Policy,
) -> anyhow::Result<()> {
    let dir = rt.data_dir.join("mcp");
    std::fs::create_dir_all(&dir)?;
    // 67 §5.1: `mcp/*.json` and `mcp/config.yaml` replicate; `repos/` does not (a directory).
    tokio::spawn(::replica::files::mirror_at(
        rt.data_dir.join("mcp.sqlite"),
        dir.clone(),
        "mcp",
        std::time::Duration::from_secs(120),
        None,
    ));
    #[cfg(not(target_os = "ios"))]
    let sources: [DynTool; 4] = [
        Arc::new(tools::AddMcpServer),
        Arc::new(tools::RemoveMcpServer),
        Arc::new(tools::AddMcpRepo),
        Arc::new(tools::SyncMcpRepos),
    ];
    #[cfg(target_os = "ios")]
    let sources: [DynTool; 2] = [
        Arc::new(tools::AddMcpServer),
        Arc::new(tools::RemoveMcpServer),
    ];
    for tool in sources {
        registry.ask(RegisterTool(tool)).await?;
    }
    let natives = registry.ask(NonMcpToolNames).await?;
    let auth_dir = ::oauth::Store::new(&rt.data_dir).mcp_dir();
    let allow_private_network = web_allow_private_network(rt);
    let mcp = Mcp::spawn_with_mailbox(
        Mcp {
            state: State {
                natives,
                attached: true,
                ..State::default()
            },
            dir: dir.clone(),
            auth_dir: auth_dir.clone(),
            registry: registry.clone(),
            policy,
            allow_private_network,
            rt: rt.clone(),
            machine: machine(),
            origin: None,
            paired,
        },
        runtime::subscriber_mailbox(),
    );
    registry.ask(AttachMcp(mcp.downgrade())).await?;
    mcp.register(MCP_ACTOR)?;
    mcp.tell(Reconcile).await?;
    tokio::spawn(proactive_oauth_refresher(
        dir.clone(),
        auth_dir,
        allow_private_network,
        rt.shutdown.clone(),
    ));

    #[cfg(not(target_os = "ios"))]
    {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                // 187: only server configs, `config.yaml` and `homes.yaml` matter; an
                // audit append or an image write is no reason to reconcile.
                let config = |p: &PathBuf| {
                    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                        !n.starts_with('.')
                            && (n.ends_with(".json") || n == "config.yaml" || n == HOMES)
                    })
                };
                if res.is_ok_and(|e| e.paths.iter().any(config)) {
                    let _ = tx.send(());
                }
            })?;
        watcher.watch(&dir, notify::RecursiveMode::NonRecursive)?;
        tokio::spawn(async move {
            let _watcher = watcher;
            while rx.recv().await.is_some() {
                // ponytail: fixed 300ms debounce; editors save in bursts. Tune if a
                // reconnect storm ever shows up.
                tokio::time::sleep(Duration::from_millis(300)).await;
                while rx.try_recv().is_ok() {}
                if mcp.tell(Reconcile).await.is_err() {
                    break;
                }
            }
        });
    }
    Ok(())
}

/// How often the hub scans HTTP MCP servers for tokens nearing expiry.
const OAUTH_REFRESH_TICK: Duration = Duration::from_secs(60);
const OAUTH_REFRESH_BACKOFF_MIN: Duration = Duration::from_secs(60);
const OAUTH_REFRESH_BACKOFF_MAX: Duration = Duration::from_secs(60 * 60);

/// Hub-only background loop that imports legacy `<auth_dir>/<server>.json`
/// files once the vault is open and proactively refreshes HTTP MCP OAuth grants
/// within [`oauth::PROACTIVE_REFRESH_MARGIN_SECS`] of expiry so non-hub peers
/// receive fresh tokens via vault replication before entering rmcp's 30 s
/// refresh window.
async fn proactive_oauth_refresher(
    dir: PathBuf,
    auth_dir: PathBuf,
    allow_private_network: bool,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let mut migrated = false;
    // Per-server failure backoff: `(grant_version, consecutive_failures, next_try)`.
    let mut backoff: HashMap<String, (u32, u32, tokio::time::Instant)> = HashMap::new();
    // Wait briefly for `SecretsPlugin` to install the vault grants hook at boot.
    tokio::select! {
        () = tokio::time::sleep(Duration::from_secs(2)) => {}
        () = shutdown.cancelled() => return,
    }
    let mut tick = tokio::time::interval(OAUTH_REFRESH_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        #[cfg(test)]
        if let Some(_grants) = secrets::test_grants_try_read()
            && let Some(_secrets) = secrets::test_secrets_try_read()
        {
            run_oauth_refresh_tick(
                &dir,
                &auth_dir,
                allow_private_network,
                &mut migrated,
                &mut backoff,
            )
            .await;
        }
        #[cfg(not(test))]
        run_oauth_refresh_tick(
            &dir,
            &auth_dir,
            allow_private_network,
            &mut migrated,
            &mut backoff,
        )
        .await;
        tokio::select! {
            _ = tick.tick() => {}
            () = shutdown.cancelled() => return,
        }
    }
}

async fn run_oauth_refresh_tick(
    dir: &Path,
    auth_dir: &Path,
    allow_private_network: bool,
    migrated: &mut bool,
    backoff: &mut HashMap<String, (u32, u32, tokio::time::Instant)>,
) {
    if !*migrated {
        *migrated = oauth::migrate_files(auth_dir).await;
    }
    if ::oauth::is_hub() {
        refresh_due_mcp_oauth(dir, auth_dir, allow_private_network, backoff).await;
    } else {
        backoff.clear();
    }
}

/// Scan configured HTTP MCP servers and proactively refresh grants nearing
/// expiry. Under `#[cfg(test)]`, callers must hold `TEST_GRANTS_LOCK` and
/// `TEST_OVERRIDE_LOCK` (as [`proactive_oauth_refresher`] does for each tick).
async fn refresh_due_mcp_oauth(
    dir: &Path,
    auth_dir: &Path,
    default_allow_private: bool,
    backoff: &mut HashMap<String, (u32, u32, tokio::time::Instant)>,
) {
    if secrets::sealed().is_some() {
        return;
    }
    let gates = load_gates(&dir.join("config.yaml"));
    let servers = desired(dir);
    backoff.retain(|name, _| servers.contains_key(name));
    let now = tokio::time::Instant::now();
    for (name, spec) in servers {
        if !::oauth::is_hub() {
            return;
        }
        if gates.server_off(&name) {
            continue;
        }
        let Transport::Http {
            url,
            headers,
            allow_private_network,
            ..
        } = &spec.transport
        else {
            continue;
        };
        if headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"))
        {
            continue;
        }
        let Some(version) =
            oauth::due_for_refresh(&name, auth_dir, oauth::PROACTIVE_REFRESH_MARGIN_SECS)
        else {
            backoff.remove(&name);
            continue;
        };
        if let Some((ver, _, next_try)) = backoff.get(&name)
            && *ver == version
            && now < *next_try
        {
            continue;
        }
        let allow_private = allow_private_network.unwrap_or(default_allow_private);
        match proactive_refresh_one(&name, url, auth_dir, allow_private).await {
            Ok(true) => {
                backoff.remove(&name);
                tracing::info!(server = %name, "mcp oauth: proactively refreshed token");
            }
            Ok(false) => {
                backoff.remove(&name);
            }
            Err(e) => {
                let failures = backoff
                    .get(&name)
                    .filter(|(ver, _, _)| *ver == version)
                    .map_or(1, |(_, f, _)| f.saturating_add(1));
                let wait = OAUTH_REFRESH_BACKOFF_MIN
                    .saturating_mul(1u32 << (failures - 1).min(6))
                    .min(OAUTH_REFRESH_BACKOFF_MAX);
                if failures == 1 {
                    tracing::warn!(
                        server = %name,
                        error = %e,
                        retry_in_secs = wait.as_secs(),
                        "mcp oauth: proactive refresh failed"
                    );
                } else {
                    tracing::debug!(
                        server = %name,
                        error = %e,
                        failures,
                        retry_in_secs = wait.as_secs(),
                        "mcp oauth: proactive refresh still failing"
                    );
                }
                backoff.insert(name, (version, failures, now + wait));
            }
        }
    }
}

async fn proactive_refresh_one(
    name: &str,
    raw_url: &str,
    auth_dir: &Path,
    allow_private: bool,
) -> anyhow::Result<bool> {
    let url = expand(raw_url).await?;
    let mut manager = oauth::authorization_manager(url.as_str(), allow_private, None).await?;
    manager.set_credential_store(oauth::McpCredStore::runtime(
        name.to_owned(),
        auth_dir.join(format!("{name}.json")),
    ));
    if !manager.initialize_from_store().await? {
        return Ok(false);
    }
    // Re-check after metadata discovery in case an active connection refreshed meanwhile.
    if oauth::due_for_refresh(name, auth_dir, oauth::PROACTIVE_REFRESH_MARGIN_SECS).is_none() {
        return Ok(false);
    }
    manager.refresh_token().await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Invoke, ListTools, ToolSourceOf};

    const DIR: &str = "/data/mcp";

    fn parse_file(stem: &str, json: &Value) -> Vec<(String, ServerSpec)> {
        super::parse_file(stem, json, Path::new(DIR))
    }

    fn stdio(command: &str, args: &[&str], env: &[(&str, &str)]) -> ServerSpec {
        ServerSpec {
            transport: Transport::Stdio {
                command: command.into(),
                args: args.iter().map(|s| s.to_string()).collect(),
                env: env
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                cwd: None,
            },
            timeout: None,
        }
    }

    fn call_result(v: Value) -> rmcp::model::CallToolResult {
        serde_json::from_value(v).unwrap()
    }

    fn b64(bytes: &[u8]) -> String {
        BASE64.encode(bytes)
    }

    #[test]
    fn output_turns_image_audio_and_blob_blocks_into_files_in_source_order() {
        use image::ImageFormat;
        let guard = crate::test_dir("mcp-img");
        let dir = guard.path().to_path_buf();
        let media_dir = dir.join("media");
        let (png, jpg) = (
            b64(&images::tests::encoded(ImageFormat::Png, 2, 2, 1)),
            b64(&images::tests::encoded(ImageFormat::Jpeg, 2, 2, 1)),
        );
        let wav = b64(b"RIFF\x24\x00\x00\x00WAVEfmt ");
        let mp4 = b64(b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00");
        let out = output_with_dirs(
            call_result(serde_json::json!({
                "content": [
                    { "type": "text", "text": "before" },
                    { "type": "image", "data": png, "mimeType": "image/png" },
                    { "type": "audio", "data": wav, "mimeType": "audio/wav" },
                    { "type": "resource", "resource": { "uri": "file:///r.txt", "text": "embedded" } },
                    { "type": "resource", "resource": { "uri": "file:///r.bin", "blob": mp4 } },
                    { "type": "image", "data": jpg, "mimeType": "image/jpeg" },
                    { "type": "text", "text": "after" },
                ],
                "structuredContent": {
                    "shot": png,
                    "audio": wav,
                    "nested": [ { "again": png } ],
                    "other": "kept"
                },
            })),
            &dir,
            &media_dir,
        );
        assert!(!out.is_error);
        assert_eq!(out.files.len(), 4);
        assert_eq!(out.files[0].extension().unwrap(), "png");
        assert!(out.files[0].starts_with(&dir));
        assert_eq!(out.files[1].extension().unwrap(), "wav");
        assert!(out.files[1].starts_with(&media_dir));
        assert_eq!(out.files[2].extension().unwrap(), "mp4");
        assert!(out.files[2].starts_with(&media_dir));
        assert_eq!(out.files[3].extension().unwrap(), "jpg");
        assert!(out.files[3].starts_with(&dir));
        assert!(out.files.iter().all(|f| f.is_file()));
        let lines: Vec<&str> = out.content.lines().collect();
        assert_eq!(lines.len(), 7);
        assert_eq!(lines[0], "before");
        assert_eq!(
            lines[1],
            format!("image saved to {}", out.files[0].display())
        );
        assert_eq!(
            lines[2],
            format!("audio saved to {}", out.files[1].display())
        );
        assert_eq!(lines[3], "embedded");
        assert_eq!(
            lines[4],
            format!("resource file:///r.bin saved to {}", out.files[2].display())
        );
        assert_eq!(
            lines[5],
            format!("image saved to {}", out.files[3].display())
        );
        assert_eq!(lines[6], "after");
        // No base64 anywhere the model reads; exact repeats in structured
        // content became the path, everything else stayed.
        let structured = out.structured.unwrap();
        let dump = serde_json::to_string(&structured).unwrap();
        assert!(!out.content.contains(&png) && !out.content.contains(&jpg));
        assert!(!out.content.contains(&wav) && !out.content.contains(&mp4));
        assert!(!dump.contains(&png) && !dump.contains(&wav));
        let path = out.files[0].display().to_string();
        assert_eq!(structured["shot"], path);
        assert_eq!(structured["audio"], out.files[1].display().to_string());
        assert_eq!(structured["nested"][0]["again"], path);
        assert_eq!(structured["other"], "kept");
        assert_eq!(structured["files"].as_array().unwrap().len(), 4);
        assert_eq!(structured["media"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn output_degrades_oversized_or_bad_images_without_failing_call_or_echoing_payload() {
        use image::ImageFormat;
        let guard = crate::test_dir("mcp-bad");
        let img_dir = guard.path().join("images");
        let media_dir = guard.path().join("media");
        let png = images::tests::encoded(ImageFormat::Png, 2, 2, 1);

        let check = |data: String, mime: &str, expected_ext: &str, needle: &str| {
            let out = output_with_dirs(
                call_result(serde_json::json!({
                    "content": [
                        { "type": "text", "text": "ok" },
                        { "type": "image", "data": data, "mimeType": mime },
                    ],
                })),
                &img_dir,
                &media_dir,
            );
            assert!(
                !out.is_error,
                "bad/oversized image must not fail call: {}",
                out.content
            );
            assert!(
                out.content.starts_with("ok\nimage saved to "),
                "{}",
                out.content
            );
            assert!(out.content.contains(needle), "{}", out.content);
            assert!(
                !out.content.contains(&data[..8]),
                "payload leaked: {}",
                out.content
            );
            assert_eq!(out.files.len(), 1);
            assert!(out.files[0].starts_with(&media_dir), "{:?}", out.files[0]);
            assert_eq!(out.files[0].extension().unwrap(), expected_ext);
            assert!(out.files[0].is_file());
            let structured = out.structured.expect("structured media metadata");
            assert_eq!(structured["media"][0]["degraded"], true);
        };

        check(
            b64(&png),
            "image/jpeg",
            "png",
            "content is image/png but was labeled image/jpeg",
        );
        check(
            b64(b"not an image at all"),
            "image/png",
            "png",
            "not a recognized image",
        );
        check(
            b64(&png[..png.len() / 2]),
            "image/png",
            "png",
            "invalid image/png",
        );
        check("%%%not base64%%%".into(), "image/png", "bin", "not base64");
        check(b64(&png), "image/bmp", "png", "not a supported image type");

        // Oversized (> 5 MiB) PNG degrades cleanly to a saved file in `media_dir` with sniffed `.png`.
        let mut big_png = png.clone();
        big_png.resize(images::MAX_IMAGE_BYTES as usize + 128, 0);
        check(b64(&big_png), "image/png", "png", "exceeds 5 MB");
    }

    #[tokio::test]
    async fn materialize_resource_link_reports_http_url_and_reads_non_http_resource() {
        let _secrets = secrets::test_secrets_read();
        use rmcp::model::{
            ListToolsResult, ReadResourceRequestParams, ReadResourceResult, Resource,
            ResourceContents, ServerCapabilities, ServerConfig,
        };
        use rmcp::service::{RequestContext, RoleServer, ServiceExt};
        use rmcp::{ErrorData, ServerHandler};

        #[derive(Clone)]
        struct ResourceServer;

        impl ServerHandler for ResourceServer {
            fn get_info(&self) -> ServerConfig {
                ServerConfig::new(
                    ServerCapabilities::builder()
                        .enable_tools()
                        .enable_resources()
                        .build(),
                )
            }

            async fn list_tools(
                &self,
                _request: Option<rmcp::model::PaginatedRequestParams>,
                _context: RequestContext<RoleServer>,
            ) -> Result<ListToolsResult, ErrorData> {
                Ok(ListToolsResult::with_all_items(Vec::new()))
            }

            async fn read_resource(
                &self,
                request: ReadResourceRequestParams,
                _context: RequestContext<RoleServer>,
            ) -> Result<rmcp::model::ReadResourceResponse, ErrorData> {
                if request.uri == "mcp://renders/clip-1" {
                    let mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00moov";
                    return Ok(ReadResourceResult::new(vec![
                        ResourceContents::blob(b64(mp4), request.uri).with_mime_type("video/mp4"),
                    ])
                    .into());
                }
                Err(ErrorData::resource_not_found("missing", None))
            }
        }

        let (server_io, client_io) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(async move {
            if let Ok(running) = ResourceServer.serve(server_io).await {
                let _ = running.waiting().await;
            }
        });
        let service = Arc::new(
            client::McpClientHandler::new("res-srv".into())
                .serve(client_io)
                .await
                .unwrap(),
        );

        let guard = crate::test_dir("mcp-reslink");
        let img_dir = guard.path().join("images");
        let media_dir = guard.path().join("media");
        let cx = ToolCx {
            session: runtime::SessionId::new(),
            call_id: "c1".into(),
            quiet: false,
            resources: crate::resources::SessionResources::durable_arc(guard.path()),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };

        let mut http_link = Resource::new("https://cdn.example/out/video.mp4", "video.mp4");
        http_link.mime_type = Some("video/mp4".into());
        let mut server_link = Resource::new("mcp://renders/clip-1", "clip-1");
        server_link.mime_type = Some("video/mp4".into());

        let result = rmcp::model::CallToolResult::success(vec![
            ContentBlock::ResourceLink(http_link),
            ContentBlock::ResourceLink(server_link),
        ]);

        let mut call_args = serde_json::Map::new();
        call_args.insert("model".into(), Value::String("veo-3".into()));
        call_args.insert("prompt".into(), Value::String("stormy sea".into()));
        call_args.insert("seed".into(), Value::from(7));
        let prov_ctx = ProvenanceContext {
            server: "res-srv",
            tool: "render_clip",
            args: &call_args,
        };

        let out = materialize_output(
            result,
            &img_dir,
            &media_dir,
            Some(&service),
            Some(&prov_ctx),
            &cx,
        )
        .await;
        assert!(!out.is_error, "{}", out.content);
        // Non-http link was fetched via resources/read and materialized to media_dir.
        assert_eq!(out.files.len(), 1);
        assert!(out.files[0].starts_with(&media_dir));
        assert_eq!(out.files[0].extension().unwrap(), "mp4");
        assert!(out.files[0].is_file());

        // Provenance sidecar written beside the materialized resource_link blob.
        let sidecar = provenance::sidecar_path(&out.files[0]);
        assert!(
            sidecar.is_file(),
            "expected provenance sidecar at {:?}",
            sidecar
        );
        let prov: provenance::Provenance =
            serde_json::from_str(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
        assert_eq!(prov.server.as_deref(), Some("res-srv"));
        assert_eq!(prov.tool.as_deref(), Some("render_clip"));
        assert_eq!(prov.model.as_deref(), Some("veo-3"));
        assert_eq!(prov.prompt.as_deref(), Some("stormy sea"));
        assert_eq!(prov.seed, Some(Value::from(7)));
        assert_eq!(prov.source_host.as_deref(), Some("renders"));
        assert!(prov.created_at.is_some());

        // Http link was reported in structured["downloadable_urls"].
        let structured = out.structured.expect("structured output");
        let urls = structured["downloadable_urls"].as_array().unwrap();
        assert_eq!(urls.len(), 1);
        assert_eq!(urls[0]["url"], "https://cdn.example/out/video.mp4");
        assert_eq!(urls[0]["mime_type"], "video/mp4");
        assert_eq!(structured["media"][0]["uri"], "mcp://renders/clip-1");
        server_task.abort();
    }

    #[tokio::test]
    async fn materialize_writes_provenance_for_audio_blob_and_degraded_images() {
        let _secrets = secrets::test_secrets_read();
        let guard = crate::test_dir("mcp-prov");
        let img_dir = guard.path().join("images");
        let media_dir = guard.path().join("media");
        let cx = ToolCx {
            session: runtime::SessionId::new(),
            call_id: "c2".into(),
            quiet: false,
            resources: crate::resources::SessionResources::durable_arc(guard.path()),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };

        let wav = b"RIFF\x24\x00\x00\x00WAVEfmt ";
        let mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00moov";
        let result = call_result(serde_json::json!({
            "content": [
                { "type": "audio", "data": b64(wav), "mimeType": "audio/wav" },
                {
                    "type": "resource",
                    "resource": {
                        "uri": "https://cdn.provider.example/clip.mp4?X-Amz-Signature=top-secret",
                        "mimeType": "video/mp4",
                        "blob": b64(mp4),
                    }
                },
            ],
            "structuredContent": {
                "provider": "elevenlabs",
                "request_id": "req-99",
                "cost": { "usd": 0.12 },
            }
        }));

        let mut call_args = serde_json::Map::new();
        call_args.insert("model".into(), Value::String("sfx-v2".into()));
        call_args.insert("prompt".into(), Value::String("thunderclap".into()));
        call_args.insert("duration".into(), Value::from(4));
        let prov_ctx = ProvenanceContext {
            server: "audio-srv",
            tool: "make_sfx",
            args: &call_args,
        };

        let out =
            materialize_output(result, &img_dir, &media_dir, None, Some(&prov_ctx), &cx).await;
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.files.len(), 2);

        // Check audio provenance sidecar.
        let audio_sidecar = provenance::sidecar_path(&out.files[0]);
        let audio_prov: provenance::Provenance =
            serde_json::from_str(&std::fs::read_to_string(&audio_sidecar).unwrap()).unwrap();
        assert_eq!(audio_prov.provider.as_deref(), Some("elevenlabs"));
        assert_eq!(audio_prov.server.as_deref(), Some("audio-srv"));
        assert_eq!(audio_prov.tool.as_deref(), Some("make_sfx"));
        assert_eq!(audio_prov.model.as_deref(), Some("sfx-v2"));
        assert_eq!(audio_prov.prompt.as_deref(), Some("thunderclap"));
        assert_eq!(audio_prov.request_id.as_deref(), Some("req-99"));
        assert_eq!(audio_prov.cost, Some(serde_json::json!({ "usd": 0.12 })));
        assert_eq!(
            audio_prov.params,
            Some(serde_json::json!({ "duration": 4 }))
        );

        // Check embedded blob provenance sidecar: query string must be stripped.
        let blob_sidecar = provenance::sidecar_path(&out.files[1]);
        let raw_blob = std::fs::read_to_string(&blob_sidecar).unwrap();
        assert!(
            !raw_blob.contains("top-secret"),
            "query string leaked: {raw_blob}"
        );
        let blob_prov: provenance::Provenance = serde_json::from_str(&raw_blob).unwrap();
        assert_eq!(
            blob_prov.source_host.as_deref(),
            Some("cdn.provider.example")
        );
        assert_eq!(blob_prov.request_id.as_deref(), Some("req-99"));
    }

    #[test]
    fn output_keeps_plain_results_as_before() {
        let out = output(
            call_result(serde_json::json!({
                "content": [{ "type": "text", "text": "a" }, { "type": "text", "text": "b" }],
                "structuredContent": { "n": 1 },
                "isError": true,
            })),
            Path::new("/nonexistent"),
        );
        assert_eq!(out.content, "a\nb");
        assert!(out.is_error);
        assert_eq!(out.structured, Some(serde_json::json!({ "n": 1 })));
        assert!(out.files.is_empty());
    }

    #[test]
    fn origin_separates_backends_the_scrubbed_entry_shows_alike() {
        let _secrets = secrets::test_secrets_read();
        let dir = Path::new(DIR);
        let http = |url: &str| ServerSpec {
            transport: Transport::Http {
                url: url.into(),
                headers: BTreeMap::new(),
                oauth: None,
                allow_private_network: None,
            },
            timeout: None,
        };
        let (a, b) = (
            http("https://api.example/mcp?region=eu&token=s3cret"),
            http("https://api.example/mcp?region=us&token=s3cret"),
        );
        assert_ne!(a.origin("srv"), b.origin("srv"));
        assert_ne!(a.origin("srv"), a.origin("other"));
        assert_eq!(a.entry(dir), b.entry(dir));
        assert_eq!(
            a.entry(dir),
            McpEntry::Http {
                url: "https://api.example/mcp".into()
            }
        );
        let shown = serde_json::to_string(&a.entry(dir)).unwrap() + &a.origin("srv");
        assert!(!shown.contains("s3cret") && !shown.contains("region"));

        let (c, d) = (
            stdio(
                "srv",
                &["--keyspace", "prod", "--token", "abc"],
                &[("K", "v1")],
            ),
            stdio(
                "srv",
                &["--keyspace", "stage", "--token", "abc"],
                &[("K", "v1")],
            ),
        );
        assert_ne!(c.origin("srv"), d.origin("srv"));
        // A changed env value or credential is a new identity too, conservatively.
        assert_ne!(
            c.origin("srv"),
            stdio(
                "srv",
                &["--keyspace", "prod", "--token", "abc"],
                &[("K", "v2")]
            )
            .origin("srv")
        );
        assert_ne!(
            c.origin("srv"),
            stdio(
                "srv",
                &["--keyspace", "prod", "--token", "xyz"],
                &[("K", "v1")]
            )
            .origin("srv")
        );
        // The entry shows argv and env *names* but never the credential;
        // which non-credential values the name heuristic also masks is
        // incidental and not pinned here.
        let shown = serde_json::to_string(&c.entry(dir)).unwrap() + &c.origin("srv");
        assert!(!shown.contains("abc"), "token leaked: {shown}");
        let McpEntry::Stdio { args, env, .. } = c.entry(dir) else {
            panic!("stdio entry");
        };
        assert_eq!(args.len(), 4);
        assert_eq!(
            [args[0].as_str(), args[2].as_str(), args[3].as_str()],
            ["--keyspace", "--token", "<redacted>"]
        );
        assert_eq!(env, ["K"]);
        assert_eq!(
            scrub_argv(&[
                "--api-key=abc".into(),
                "-p".into(),
                "pw".into(),
                "--v".into()
            ]),
            ["--api-key=<redacted>", "-p", "<redacted>", "--v"]
        );
    }

    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn expand_uses_the_shell_and_keeps_quotes_literal() {
        let _secrets = secrets::test_secrets_read();
        // SAFETY: test-only unique key, set before any thread reads it.
        unsafe { std::env::set_var("THEUTH_MCP_T", "tok") };
        assert_eq!(
            expand("Bearer ${THEUTH_MCP_T}-$(printf hi)-\"q\" \\$lit")
                .await
                .unwrap(),
            "Bearer tok-hi-\"q\" $lit"
        );
        assert_eq!(expand("plain \"text\" ").await.unwrap(), "plain \"text\" ");
        assert_eq!(expand("$(false)x").await.unwrap(), "x");
    }

    #[test]
    fn expand_env_vars_expands_dollar_and_braced_vars() {
        // SAFETY: test-only unique keys, set before any thread reads them.
        unsafe {
            std::env::set_var("THEUTH_MCP_IOS_TOK", "tok123");
            std::env::set_var("THEUTH_MCP_IOS_EMPTY", "");
        }
        assert_eq!(
            expand_env_vars("Bearer $THEUTH_MCP_IOS_TOK"),
            "Bearer tok123"
        );
        assert_eq!(
            expand_env_vars(
                "https://${THEUTH_MCP_IOS_HOST:-api.example.com}/mcp?k=${THEUTH_MCP_IOS_TOK}"
            ),
            "https://api.example.com/mcp?k=tok123"
        );
        assert_eq!(
            expand_env_vars("${THEUTH_MCP_IOS_EMPTY:-fallback}:${THEUTH_MCP_IOS_EMPTY-empty}"),
            "fallback:"
        );
        assert_eq!(
            expand_env_vars("literal \\$THEUTH_MCP_IOS_TOK and $5"),
            "literal $THEUTH_MCP_IOS_TOK and $5"
        );
    }

    #[test]
    fn cwd_relative_joins_mcp_dir_absolute_kept() {
        let cwd = |c: &str| {
            parse_file("s", &serde_json::json!({"command": "node", "cwd": c}))
                .remove(0)
                .1
                .cwd()
                .map(Path::to_path_buf)
        };
        assert_eq!(
            cwd("repos/my-server"),
            Some(PathBuf::from("/data/mcp/repos/my-server"))
        );
        assert_eq!(cwd("/opt/srv"), Some(PathBuf::from("/opt/srv")));
        assert_eq!(stdio("x", &[], &[]).cwd(), None);
    }

    #[test]
    fn repo_detected_from_cwd_inside_a_clone() {
        let guard = crate::test_dir("mcp");
        let dir = guard.path().to_path_buf();
        std::fs::create_dir_all(dir.join("repos/srv/.git")).unwrap();
        std::fs::create_dir_all(dir.join("repos/plain")).unwrap();
        let spec = |cwd: &str| {
            super::parse_file(
                "s",
                &serde_json::json!({"command": "node", "cwd": cwd}),
                &dir,
            )
            .remove(0)
            .1
        };
        assert_eq!(
            repo_of(&dir, &spec("repos/srv/dist")).as_deref(),
            Some("srv")
        );
        assert_eq!(repo_of(&dir, &spec("repos/plain")), None, "no .git");
        assert_eq!(repo_of(&dir, &spec("/elsewhere")), None);
        assert_eq!(repo_of(&dir, &stdio("x", &[], &[])), None);
    }

    #[test]
    fn remove_entry_disables_in_multi_server_file_deletes_bare_file() {
        let original = serde_json::json!({"mcpServers": {
            "a": {"command": "x", "args": ["1"]},
            "b": {"command": "y", "env": {"K": "v"}},
            "c": {"url": "https://c.example/mcp"}
        }});
        let mut json = original.clone();
        assert_eq!(
            remove_entry(&mut json, "file", "b"),
            Some(FileEdit::Rewrite)
        );
        assert_eq!(json["mcpServers"]["b"]["disabled"], Value::Bool(true));
        assert_eq!(json["mcpServers"]["b"]["command"], "y");
        assert_eq!(json["mcpServers"]["a"], original["mcpServers"]["a"]);
        assert_eq!(json["mcpServers"]["c"], original["mcpServers"]["c"]);
        // Reserialised, the loader now skips b and still sees a and c.
        let back: Value =
            serde_json::from_slice(&serde_json::to_vec_pretty(&json).unwrap()).unwrap();
        let names: Vec<String> = parse_file("file", &back)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["a", "c"]);
        assert_eq!(remove_entry(&mut json, "file", "zzz"), None);

        // Top-level entries (no wrapper) work too.
        let mut flat = serde_json::json!({"a": {"command": "x"}, "b": {"command": "y"}});
        assert_eq!(remove_entry(&mut flat, "f", "a"), Some(FileEdit::Rewrite));
        assert_eq!(flat["a"]["disabled"], Value::Bool(true));
        assert!(flat["b"].get("disabled").is_none());

        let mut bare = serde_json::json!({"command": "npx", "args": ["-y", "x"]});
        assert_eq!(
            remove_entry(&mut bare, "everything", "everything"),
            Some(FileEdit::Delete)
        );
        assert_eq!(remove_entry(&mut bare, "everything", "other"), None);
    }

    #[test]
    fn claude_desktop_mcp_servers() {
        let json = serde_json::json!({"mcpServers": {
            "everything": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-everything"]},
            "fs": {"command": "uvx", "args": ["mcp-fs"], "env": {"ROOT": "/tmp"}}
        }});
        assert_eq!(
            parse_file("a", &json),
            vec![
                (
                    "everything".into(),
                    stdio(
                        "npx",
                        &["-y", "@modelcontextprotocol/server-everything"],
                        &[]
                    )
                ),
                ("fs".into(), stdio("uvx", &["mcp-fs"], &[("ROOT", "/tmp")])),
            ]
        );
    }

    #[test]
    fn opencode_array_command_and_environment() {
        let json = serde_json::json!({"mcp": {"everything": {
            "type": "local",
            "command": ["npx", "-y", "@modelcontextprotocol/server-everything"],
            "environment": {"A": "1"}
        }}});
        assert_eq!(
            parse_file("o", &json),
            vec![(
                "everything".into(),
                stdio(
                    "npx",
                    &["-y", "@modelcontextprotocol/server-everything"],
                    &[("A", "1")]
                )
            )]
        );
    }

    #[test]
    fn vscode_servers_with_type_stdio() {
        let json = serde_json::json!({"servers": {"everything": {
            "type": "stdio", "command": "npx", "args": ["-y", "x"]
        }}});
        assert_eq!(
            parse_file("v", &json),
            vec![("everything".into(), stdio("npx", &["-y", "x"], &[]))]
        );
    }

    #[test]
    fn bare_entry_named_by_stem() {
        let json = serde_json::json!({"command": "npx", "args": ["-y", "x"]});
        assert_eq!(
            parse_file("everything", &json),
            vec![("everything".into(), stdio("npx", &["-y", "x"], &[]))]
        );
    }

    #[test]
    fn remote_url_with_headers_and_oauth() {
        let json = serde_json::json!({"mcpServers": {
            "api": {"type": "sse", "url": "https://x.example/mcp", "headers": {"Authorization": "Bearer t"}},
            "slack": {"url": "https://s.example/mcp", "oauth": {"client_id": "id", "scopes": ["a"], "redirect_uri": "http://localhost:8765/cb"}},
            "bad": {"url": "https://b.example/mcp", "oauth": {"client_secret": "no id"}}
        }});
        let http = |url: &str, headers: &[(&str, &str)], oauth| ServerSpec {
            transport: Transport::Http {
                url: url.into(),
                headers: headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                oauth,
                allow_private_network: None,
            },
            timeout: None,
        };
        // Key order depends on whether `serde_json/preserve_order` is unified in.
        let mut got = parse_file("r", &json);
        got.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            got,
            vec![
                (
                    "api".into(),
                    http(
                        "https://x.example/mcp",
                        &[("Authorization", "Bearer t")],
                        None
                    )
                ),
                (
                    "bad".into(),
                    http(
                        "https://b.example/mcp",
                        &[],
                        Some(OauthClient {
                            client_secret: Some("no id".into()),
                            ..OauthClient::default()
                        })
                    )
                ),
                (
                    "slack".into(),
                    http(
                        "https://s.example/mcp",
                        &[],
                        Some(OauthClient {
                            client_id: Some("id".into()),
                            client_secret: None,
                            scopes: vec!["a".into()],
                            redirect_uri: Some("http://localhost:8765/cb".into()),
                        })
                    )
                ),
            ]
        );
    }

    #[test]
    fn oauth_redirect_port_comes_from_the_uri() {
        let c = |uri: &str| OauthClient {
            redirect_uri: Some(uri.into()),
            ..OauthClient::default()
        };
        assert_eq!(OauthClient::default().redirect(), Ok((0, None)));
        assert_eq!(
            c("http://localhost:8765/callback").redirect(),
            Ok((8765, Some("http://localhost:8765/callback".into())))
        );
        assert_eq!(c("http://127.0.0.1/cb").redirect().map(|(p, _)| p), Ok(80));
        assert!(c("not a url").redirect().is_err());
    }

    #[test]
    fn disabled_entries_skipped() {
        let json = serde_json::json!({"mcpServers": {
            "a": {"command": "x", "enabled": false},
            "b": {"command": "y", "disabled": true},
            "c": {"command": "z"}
        }});
        assert_eq!(
            parse_file("d", &json),
            vec![("c".into(), stdio("z", &[], &[]))]
        );
    }

    #[test]
    fn gates_resolution() {
        let g: Gates = serde_yaml::from_str(
            "servers:\n  e:\n    risk: read_only\n    tools:\n      echo: destructive\n      slow: off\n  f:\n    risk: off\n",
        )
        .unwrap();
        assert_eq!(g.for_tool("e", "echo"), Some(Gate::Destructive));
        assert_eq!(g.for_tool("e", "slow"), Some(Gate::Off));
        assert_eq!(g.for_tool("e", "other"), Some(Gate::ReadOnly));
        assert!(g.server_off("f"));
        assert_eq!(g.for_tool("unknown", "x"), None);
        assert_eq!(serde_yaml::from_str::<Option<Gates>>("").unwrap(), None);
        // Old allow|ask|deny files fail to parse (12 §5: no migration).
        assert!(serde_yaml::from_str::<Gates>("servers:\n  e:\n    gate: allow\n").is_err());
        assert!(serde_yaml::from_str::<Gates>("servers:\n  e:\n    risk: allow\n").is_err());
    }

    #[test]
    fn risk_from_annotations_then_gates() {
        use rmcp::model::{Tool, ToolAnnotations};
        let tool = |a: Option<ToolAnnotations>| {
            let mut t = Tool::new("t", "", serde_json::Map::new());
            t.annotations = a;
            t
        };
        let g = Gates::default();
        assert_eq!(risk_of(&g, "s", &tool(None)), Risk::Mutating);
        assert_eq!(
            risk_of(&g, "s", &tool(Some(ToolAnnotations::new().read_only(true)))),
            Risk::ReadOnly
        );
        assert_eq!(
            risk_of(
                &g,
                "s",
                &tool(Some(ToolAnnotations::new().destructive(true)))
            ),
            Risk::Destructive
        );
        // Unset destructive_hint is *not* destructive here (12 §5).
        assert_eq!(
            risk_of(&g, "s", &tool(Some(ToolAnnotations::new()))),
            Risk::Mutating
        );
        let mut g = Gates::default();
        g.set("s", None, Some(Gate::ReadOnly));
        assert_eq!(
            risk_of(
                &g,
                "s",
                &tool(Some(ToolAnnotations::new().destructive(true)))
            ),
            Risk::ReadOnly,
            "server line beats annotations"
        );
        g.set("s", Some("t"), Some(Gate::Off));
        assert_eq!(
            risk_of(&g, "s", &tool(None)),
            Risk::Mutating,
            "off falls back to annotations for display"
        );
    }

    /// 216 §8: manifest tools map hints exactly as MCP annotations do.
    #[test]
    fn risk_from_hints_matches_annotations() {
        assert_eq!(risk_from_hints(None, None), Risk::Mutating);
        assert_eq!(risk_from_hints(Some(true), Some(true)), Risk::ReadOnly);
        assert_eq!(risk_from_hints(Some(false), Some(true)), Risk::Destructive);
        assert_eq!(risk_from_hints(None, Some(false)), Risk::Mutating);
    }

    /// 216 §8: `plugin.*` is reserved: such an MCP server is skipped; a plugin's gate lines are
    /// read under `plugin.<name>`, tool line first.
    #[test]
    fn plugin_named_servers_refused_and_plugin_gates_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("servers.json"),
            r#"{"mcpServers": {"plugin.turns": {"command": "x"}, "ok": {"command": "y"}}}"#,
        )
        .unwrap();
        assert_eq!(wanted(dir.path()).into_keys().collect::<Vec<_>>(), ["ok"]);
        std::fs::write(
            dir.path().join("config.yaml"),
            "servers:\n  plugin.turns:\n    risk: read_only\n    tools:\n      reset: off\n",
        )
        .unwrap();
        let key = plugin_server_key("turns");
        assert_eq!(gate_for(dir.path(), &key, "reset"), Some(Gate::Off));
        assert_eq!(gate_for(dir.path(), &key, "count"), Some(Gate::ReadOnly));
        assert_eq!(gate_for(dir.path(), "plugin.other", "count"), None);
    }

    #[test]
    fn gates_set_roundtrip_drops_empty() {
        let mut g = Gates::default();
        g.set("e", Some("echo"), Some(Gate::Off));
        g.set("e", None, Some(Gate::ReadOnly));
        g.set("f", None, Some(Gate::Off));
        let back: Gates = serde_yaml::from_str(&serde_yaml::to_string(&g).unwrap()).unwrap();
        assert_eq!(back, g);
        assert_eq!(back.own("e", "echo"), Some(Gate::Off));
        assert_eq!(back.for_tool("e", "other"), Some(Gate::ReadOnly));

        g.set("e", None, None);
        assert_eq!(
            g.for_tool("e", "echo"),
            Some(Gate::Off),
            "tool override survives"
        );
        g.set("e", Some("echo"), None);
        g.set("f", None, None);
        assert!(g.servers.is_empty(), "emptied entries dropped: {g:?}");
        assert_eq!(serde_yaml::to_string(&g).unwrap(), "servers: {}\n");
    }

    #[test]
    fn http_lifecycle_prefers_newest_and_falls_back_to_newest_initialize() {
        let ClientLifecycleMode::Auto {
            preferred_versions: v,
            legacy_version,
        } = http_lifecycle()
        else {
            panic!("HTTP lifecycle is not Auto");
        };
        assert_eq!(v[0], ProtocolVersion::LATEST);
        assert!(v.windows(2).all(|w| w[0].as_str() > w[1].as_str()), "{v:?}");
        assert_eq!(v.len(), ProtocolVersion::KNOWN_VERSIONS.len());
        assert!(
            ProtocolVersion::KNOWN_VERSIONS
                .iter()
                .all(|k| v.contains(k))
        );
        assert_eq!(
            legacy_version,
            Some(ProtocolVersion::LATEST_WITH_INITIALIZE)
        );
    }

    /// One tool (`echo` by default). `legacy` = a pre-2026-07-28 server: no 2026 version,
    /// and `server/discover` is an unknown method (-32601). `asked` = the
    /// version of the first `initialize` it saw.
    #[derive(Clone, Default)]
    struct TestServer {
        legacy: bool,
        asked: Arc<std::sync::OnceLock<ProtocolVersion>>,
        tool_name: Option<&'static str>,
        read_only: bool,
    }

    impl rmcp::ServerHandler for TestServer {
        fn get_info(&self) -> rmcp::model::ServerConfig {
            rmcp::model::ServerConfig::new(
                rmcp::model::ServerCapabilities::builder()
                    .enable_tools()
                    .build(),
            )
        }

        fn supported_protocol_versions(&self) -> std::borrow::Cow<'static, [ProtocolVersion]> {
            std::borrow::Cow::Borrowed(if self.legacy {
                ProtocolVersion::known_up_to(&ProtocolVersion::V_2025_11_25)
            } else {
                ProtocolVersion::KNOWN_VERSIONS
            })
        }

        async fn initialize(
            &self,
            request: rmcp::model::InitializeRequestParams,
            context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
        ) -> Result<rmcp::model::InitializeResult, rmcp::ErrorData> {
            let _ = self.asked.set(request.protocol_version.clone());
            context.peer.set_peer_info(request.clone());
            self.negotiate_initialize(&request)
        }

        async fn discover(
            &self,
            _context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
        ) -> Result<rmcp::model::DiscoverResult, rmcp::ErrorData> {
            if self.legacy {
                return Err(rmcp::ErrorData::method_not_found::<
                    rmcp::model::DiscoverRequestMethod,
                >());
            }
            Ok(rmcp::model::DiscoverResult::from_server_info(
                self.supported_protocol_versions().into_owned(),
                self.get_info(),
            ))
        }

        async fn list_tools(
            &self,
            _request: Option<rmcp::model::PaginatedRequestParams>,
            _context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
        ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
            let schema = serde_json::json!({"type": "object"});
            let mut tool = rmcp::model::Tool::new(
                self.tool_name.unwrap_or("echo"),
                "echo",
                schema.as_object().unwrap().clone(),
            );
            if self.read_only {
                tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));
            }
            Ok(rmcp::model::ListToolsResult::with_all_items(vec![tool]))
        }

        async fn call_tool(
            &self,
            req: CallToolRequestParams,
            _context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
        ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
            Ok(
                rmcp::model::CallToolResult::success(vec![ContentBlock::text(format!(
                    "echo:{}",
                    req.name
                ))])
                .into(),
            )
        }
    }

    /// `app` on `http://127.0.0.1:<port>/mcp` for the rest of the test.
    async fn serve_http(app: axum::Router) -> ServerSpec {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        ServerSpec {
            transport: Transport::Http {
                url,
                headers: BTreeMap::new(),
                oauth: None,
                allow_private_network: None,
            },
            timeout: None,
        }
    }

    async fn serve_mcp(server: TestServer) -> ServerSpec {
        use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
        use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
        let svc = StreamableHttpService::new(
            move || Ok(server.clone()),
            Arc::new(LocalSessionManager::default()),
            StreamableHttpServerConfig::default(),
        );
        serve_http(axum::Router::new().route_service("/mcp", svc)).await
    }

    /// Connect, list and call `echo`; the negotiated version.
    async fn connect_list_call(spec: &ServerSpec, auth_dir: &Path) -> ProtocolVersion {
        let service = connect("t", spec, auth_dir).await.unwrap();
        let tools = service.list_all_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        let result = service
            .call_tool(CallToolRequestParams::new("echo"))
            .await
            .unwrap();
        assert_eq!(output(result, auth_dir).content, "echo:echo");
        service.peer_info().unwrap().protocol_version.clone()
    }

    #[tokio::test]
    async fn http_connect_runs_discover_at_the_latest_version() {
        let _secrets = secrets::test_secrets_read();
        let dir = crate::test_dir("mcp-modern");
        let server = TestServer::default();
        let mut spec = serve_mcp(server.clone()).await;
        // The hand-auth path; the OAuth path is the legacy case below.
        let Transport::Http { headers, .. } = &mut spec.transport else {
            unreachable!()
        };
        headers.insert("Authorization".into(), "Bearer t".into());
        assert_eq!(
            connect_list_call(&spec, dir.path()).await,
            ProtocolVersion::V_2026_07_28
        );
        assert_eq!(server.asked.get(), None, "sent initialize");
    }

    #[tokio::test]
    async fn http_connect_falls_back_to_initialize_for_a_legacy_server() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let dir = crate::test_dir("mcp-legacy");
        let server = TestServer {
            legacy: true,
            ..TestServer::default()
        };
        let spec = serve_mcp(server.clone()).await;
        let started = std::time::Instant::now();
        assert_eq!(
            connect_list_call(&spec, dir.path()).await,
            ProtocolVersion::V_2025_11_25
        );
        // D3: the fallback asks for the newest version with a handshake, not LATEST.
        assert_eq!(server.asked.get(), Some(&ProtocolVersion::V_2025_11_25));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "fallback waited on the discover timeout: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn http_401_on_the_discover_probe_is_login_required() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let dir = crate::test_dir("mcp-401");
        let app = axum::Router::new().route(
            "/mcp",
            axum::routing::any(|| async {
                (
                    axum::http::StatusCode::UNAUTHORIZED,
                    [("WWW-Authenticate", r#"Bearer realm="t""#)],
                )
            }),
        );
        let spec = serve_http(app).await;
        let Transport::Http { url, .. } = &spec.transport else {
            unreachable!()
        };
        let mcp = actor(dir.path(), None);
        let entry = serde_json::json!({ "url": url });
        std::fs::write(dir.path().join("mcp/s.json"), entry.to_string()).unwrap();
        mcp.ask(Reconcile).await.unwrap();
        settled(&mcp, "s").await;
        let s = listed(&mcp, "s").await;
        assert_eq!(
            (s.state, s.reason.as_deref(), s.auth),
            (
                McpState::Error,
                Some("s: login required (/login s)"),
                McpAuth::Required
            )
        );
        assert_eq!(
            mcp.ask(Failures("s")).await.unwrap(),
            Some(1),
            "backs off too"
        );
    }

    /// T3 (175), live: `mbx test -p tools github_mcp_live -- --ignored --nocapture`.
    /// Needs `gh auth login`; prints the protocol, the tool count and the login only.
    #[tokio::test]
    #[ignore = "live: api.githubcopilot.com with `gh auth token`"]
    async fn github_mcp_live_negotiates_the_latest_version() {
        let _secrets = secrets::test_secrets_read();
        let dir = crate::test_dir("mcp-live");
        let spec = ServerSpec {
            transport: Transport::Http {
                url: "https://api.githubcopilot.com/mcp/".into(),
                headers: BTreeMap::from([(
                    "Authorization".into(),
                    "Bearer $(gh auth token)".into(),
                )]),
                oauth: None,
                allow_private_network: None,
            },
            timeout: None,
        };
        // `{e:#}`, never `{e:?}`: no chance of a header in the panic.
        let service = connect("github", &spec, dir.path())
            .await
            .unwrap_or_else(|e| panic!("connect: {e:#}"));
        let protocol = service.peer_info().unwrap().protocol_version.clone();
        let tools = service
            .list_all_tools()
            .await
            .unwrap_or_else(|e| panic!("tools/list: {e:#}"));
        let me = service
            .call_tool(CallToolRequestParams::new("get_me"))
            .await
            .unwrap_or_else(|e| panic!("get_me: {e:#}"));
        let me = output(me, dir.path());
        assert!(!me.is_error, "get_me failed");
        let login = serde_json::from_str::<Value>(&me.content)
            .ok()
            .and_then(|v| v["login"].as_str().map(str::to_owned))
            .expect("get_me has a login");
        println!(
            "protocol={} tools={} login={login}",
            protocol.as_str(),
            tools.len()
        );
        assert_eq!(protocol, ProtocolVersion::V_2026_07_28);
        assert!(!tools.is_empty());
    }

    /// T4 (175), live: a public no-auth legacy server (gitmcp.io answers
    /// `server/discover` with 400 `Mcp-Session-Id header is required`).
    /// `mbx test -p tools legacy_mcp_live -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "live: gitmcp.io"]
    async fn legacy_mcp_live_falls_back_fast() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let dir = crate::test_dir("mcp-live-legacy");
        let spec = ServerSpec {
            transport: Transport::Http {
                url: "https://gitmcp.io/docs".into(),
                headers: BTreeMap::new(),
                oauth: None,
                allow_private_network: None,
            },
            timeout: None,
        };
        let started = std::time::Instant::now();
        let service = connect("gitmcp", &spec, dir.path())
            .await
            .unwrap_or_else(|e| panic!("connect: {e:#}"));
        let connected = started.elapsed();
        let protocol = service.peer_info().unwrap().protocol_version.clone();
        let tools = service.list_all_tools().await.unwrap();
        println!(
            "protocol={} tools={} connect={connected:?}",
            protocol.as_str(),
            tools.len()
        );
        assert!(protocol.has_initialize(), "{protocol:?}");
        assert!(!tools.is_empty());
        assert!(connected < Duration::from_secs(5), "{connected:?}");
    }

    // ---- 187: homes and the calm failure mode ----

    const MISSING: &str = "/nonexistent/mcphome-test-server";

    #[tokio::test]
    async fn mcp_live_add_has_a_bounded_connect_wait() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let root = crate::test_dir("mcp-live-timeout");
        let mcp = actor(root.path(), None);
        let started = std::time::Instant::now();
        let error = mcp
            .ask(AddServer {
                name: "slow".into(),
                entry: serde_json::json!({
                    "command": "python3",
                    "args": [concat!(env!("CARGO_MANIFEST_DIR"), "/tests/mcp_live.py"), "60"]
                }),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("connect failed") && error.contains("no response within 20s"),
            "{error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(25),
            "connect wait was not bounded"
        );
        assert!(
            !root.path().join("mcp/slow.json").exists(),
            "a timed-out add must not leave a half-added server"
        );
    }

    #[tokio::test]
    async fn mcp_live_reconnect_preserves_the_saved_entry_and_its_siblings() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let root = crate::test_dir("mcp-live-wrapper");
        let mcp = actor(root.path(), None);
        let spec = serve_mcp(TestServer::default()).await;
        let Transport::Http { url, .. } = spec.transport else {
            unreachable!()
        };
        let saved = serde_json::json!({"mcpServers": {
            "live": {"url": url},
            "sibling": {"command": MISSING, "disabled": true}
        }});
        let path = root.path().join("mcp/bundle.json");
        write_json(&path, &saved).unwrap();
        mcp.ask(Reconcile).await.unwrap();
        settled(&mcp, "live").await;
        let reply = mcp
            .ask(AddServer {
                name: "live".into(),
                entry: serde_json::json!({"command": MISSING}),
            })
            .await;
        assert!(
            reply.is_ok(),
            "reconnect must reuse the saved entry: {reply:?}"
        );
        assert!(reply.unwrap().connected);
        assert_eq!(read_json(&path).unwrap(), saved);
        assert!(
            !root.path().join("mcp/live.json").exists(),
            "reconnect must not create a duplicate entry"
        );
    }

    /// The popover's switch: `set_mcp_gate(server, null, null)` + `mcp_start` starts an
    /// `off` server for every chat and waits for its tools; a chat's `mcp:<server>` hide
    /// still hides it from that chat (and its subagent) alone; `off` stops it and its
    /// tools leave every session. `mcp_start` writes nothing and refuses an `off` server.
    #[tokio::test]
    async fn mcp_live_switch_starts_and_stops_a_server_for_every_chat() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        use crate::registry::{SetHidden, SetParent};
        let root = crate::test_dir("mcp-live-switch");
        std::fs::create_dir_all(root.path().join("mcp")).unwrap();
        let registry = crate::registry::tests::registry(Vec::new(), None);
        let mcp = Mcp::spawn(Mcp {
            state: State::default(),
            dir: root.path().join("mcp"),
            auth_dir: root.path().join("oauth"),
            registry: registry.clone(),
            policy: Policy::default(),
            allow_private_network: true,
            rt: Runtime::new(figment::Figment::new(), root.path().to_path_buf()),
            machine: None,
            origin: None,
            paired: || None,
        });
        let entry = serde_json::json!({"command": "python3", "args": [
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/mcp_live.py")
        ]})
        .to_string();
        std::fs::write(root.path().join("mcp/live.json"), &entry).unwrap();
        std::fs::write(
            root.path().join("mcp/config.yaml"),
            "servers:\n  live:\n    risk: off\n",
        )
        .unwrap();
        mcp.ask(Reconcile).await.unwrap();
        assert_eq!(listed(&mcp, "live").await.state, McpState::Off);
        let start = || {
            mcp.ask(StartServer {
                name: "live".into(),
            })
        };
        let off = start().await.unwrap_err().to_string();
        assert!(off.contains("live is off"), "{off}");

        let (chat, sub, other) = (
            runtime::SessionId::new(),
            runtime::SessionId::new(),
            runtime::SessionId::new(),
        );
        registry
            .ask(SetParent {
                session: sub,
                parent: chat,
            })
            .await
            .unwrap();
        let sees = |s| {
            let registry = registry.clone();
            async move {
                registry
                    .ask(ListTools(Some(s)))
                    .await
                    .unwrap()
                    .iter()
                    .any(|t| t.name == "live_echo")
            }
        };
        assert!(!sees(chat).await && !sees(other).await);

        // Switch on: clear the `off` line, then wait for the connect.
        let gate = |gate| SetGate {
            server: "live".into(),
            tool: None,
            gate,
        };
        mcp.ask(gate(None)).await.unwrap();
        start().await.unwrap();
        let s = listed(&mcp, "live").await;
        assert!(s.connected && s.state == McpState::Running, "{s:?}");
        for s in [chat, sub, other] {
            assert!(sees(s).await, "registered for every session");
        }
        start().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join("mcp/live.json")).unwrap(),
            entry
        );

        // The per-chat checkbox still hides it in that chat (and its subagent) only.
        let hide = |hidden| SetHidden {
            session: chat,
            tools: vec![crate::registry::mcp_server_key("live")],
            hidden,
        };
        registry.ask(hide(true)).await.unwrap();
        assert!(!sees(chat).await && !sees(sub).await && sees(other).await);
        registry.ask(hide(false)).await.unwrap();
        assert!(sees(chat).await);

        // Switch off: the process stops and its tools leave every session.
        mcp.ask(gate(Some(Gate::Off))).await.unwrap();
        let s = listed(&mcp, "live").await;
        assert!(!s.connected && s.state == McpState::Off, "{s:?}");
        for s in [chat, sub, other] {
            assert!(!sees(s).await, "unregistered everywhere");
        }
        assert!(start().await.is_err());
    }

    fn engine(id: &str) -> Machine {
        Machine {
            id: id.into(),
            name: format!("box-{id}"),
        }
    }

    /// An `Mcp` actor over `<root>/mcp`, not started: tests drive `Reconcile`.
    fn actor(root: &Path, machine: Option<Machine>) -> ActorRef<Mcp> {
        actor_paired(root, machine, || None)
    }

    fn actor_paired(root: &Path, machine: Option<Machine>, paired: Paired) -> ActorRef<Mcp> {
        std::fs::create_dir_all(root.join("mcp")).unwrap();
        Mcp::spawn(Mcp {
            state: State::default(),
            dir: root.join("mcp"),
            auth_dir: root.join("oauth"),
            registry: crate::registry::tests::registry(Vec::new(), None),
            policy: Policy::default(),
            allow_private_network: true,
            rt: Runtime::new(figment::Figment::new(), root.to_owned()),
            machine,
            origin: None,
            paired,
        })
    }

    /// `<root>/mcp/<name>.json`: a stdio server whose command is on no machine.
    fn missing(root: &Path, name: &str, args: &[&str]) {
        let entry = serde_json::json!({"command": MISSING, "args": args});
        std::fs::write(root.join(format!("mcp/{name}.json")), entry.to_string()).unwrap();
    }

    fn homes(root: &Path, yaml: &str) {
        std::fs::write(root.join("mcp").join(HOMES), yaml).unwrap();
    }

    async fn listed(mcp: &ActorRef<Mcp>, name: &str) -> McpServer {
        mcp.ask(ListServers::default())
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.name == name)
            .unwrap()
    }

    /// Failed starts in a row (= start attempts while failing); `None` = not backing off.
    struct Failures(&'static str);

    impl Message<Failures> for Mcp {
        type Reply = Option<u32>;

        async fn handle(&mut self, m: Failures, _: &mut Context<Self, Self::Reply>) -> Option<u32> {
            self.state.retry.get(m.0).map(|r| r.failures)
        }
    }

    /// Until the connect task of a just-reconciled server settled.
    async fn settled(mcp: &ActorRef<Mcp>, name: &'static str) {
        for _ in 0..200 {
            if mcp.ask(Failures(name)).await.unwrap().is_some()
                || listed(mcp, name).await.state != McpState::Connecting
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{name} never settled");
    }

    /// Log lines written on this thread (a `#[tokio::test]` runtime's only one).
    #[derive(Clone, Default)]
    struct Lines(Arc<parking_lot::Mutex<Vec<u8>>>);

    impl std::io::Write for Lines {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Lines {
        type Writer = Lines;
        fn make_writer(&'a self) -> Lines {
            self.clone()
        }
    }

    impl Lines {
        fn count(&self, needle: &str) -> usize {
            String::from_utf8_lossy(&self.0.lock())
                .lines()
                .filter(|l| l.contains(needle))
                .count()
        }
    }

    fn capture() -> (Lines, tracing::subscriber::DefaultGuard) {
        let lines = Lines::default();
        let sub = tracing_subscriber::fmt()
            .with_writer(lines.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .finish();
        (lines.clone(), tracing::subscriber::set_default(sub))
    }

    #[test]
    fn placement_backoff_and_who_may_claim() {
        let (a, b) = (engine("a"), engine("b"));
        let home = |engine: Option<&str>, everywhere: bool, off: &[&str]| Home {
            engine: engine.map(str::to_owned),
            name: None,
            everywhere,
            off: off.iter().map(|s| s.to_string()).collect(),
        };
        // `b` paired with `a` and `c`.
        let peers = ["a".to_owned(), "c".to_owned()];
        let p = Some(&peers[..]);
        let at = |h: Option<&Home>, me: Option<&Machine>| place(h, me, p);
        assert_eq!(
            at(Some(&home(Some("a"), false, &[])), Some(&a)),
            Place::Here
        );
        assert_eq!(
            at(Some(&home(Some("a"), false, &[])), Some(&b)),
            Place::Elsewhere
        );
        assert_eq!(at(Some(&home(Some("a"), true, &[])), Some(&b)), Place::Here);
        assert_eq!(
            at(Some(&home(Some("a"), true, &["b"])), Some(&b)),
            Place::OffHere
        );
        assert_eq!(at(Some(&home(None, true, &[])), Some(&b)), Place::Here);
        assert_eq!(at(None, Some(&a)), Place::Elsewhere, "unclaimed waits");
        assert_eq!(
            place(Some(&home(Some("b"), false, &[])), None, None),
            Place::Here,
            "no mesh"
        );
        // A home not paired here: only the lowest id among this engine and its peers runs it.
        let left = home(Some("x"), false, &[]);
        assert_eq!(
            at(Some(&left), Some(&b)),
            Place::Elsewhere,
            "a is lower than b"
        );
        let (b_alone, a_peers) = (Vec::<String>::new(), ["b".to_owned()]);
        assert_eq!(place(Some(&left), Some(&b), Some(&b_alone)), Place::Adopted);
        assert_eq!(place(Some(&left), Some(&a), Some(&a_peers)), Place::Adopted);
        assert_eq!(
            place(Some(&left), Some(&a), None),
            Place::Elsewhere,
            "paired set unknown"
        );
        assert!(Place::Adopted.runs() && Place::Here.runs() && !Place::Elsewhere.runs());

        let secs: Vec<u64> = (1..=10).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, [30, 60, 120, 240, 480, 960, 1800, 1800, 1800, 1800]);
        assert_eq!(backoff(u32::MAX), RETRY_CAP);

        let (mine, theirs) = (replica::PeerId("ra".into()), replica::PeerId("rb".into()));
        assert!(
            written_here(None, Some(&mine)),
            "no row: the file appeared here"
        );
        let (row_mine, row_theirs) = (Some(mine.clone()), Some(theirs));
        assert!(written_here(Some(&row_mine), Some(&mine)));
        assert!(!written_here(Some(&row_theirs), Some(&mine)));
        assert!(!written_here(Some(&row_theirs), None));
        assert!(
            !written_here(Some(&None), Some(&mine)),
            "a row with no stamp is never ours"
        );
    }

    #[tokio::test]
    async fn add_stamps_this_engine_as_home_and_other_engines_list_it_unstarted() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let a_root = crate::test_dir("mcp-home-add-a");
        let a = actor(a_root.path(), Some(engine("a")));
        let spec = serve_mcp(TestServer::default()).await;
        let Transport::Http { url, .. } = &spec.transport else {
            unreachable!()
        };
        let entry = serde_json::json!({"url": url, "headers": {"Authorization": "Bearer t"}});
        let added = a
            .ask(AddServer {
                name: "remote".into(),
                entry: entry.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            (
                added.state,
                added.home.as_deref(),
                added.home_name.as_deref(),
                added.home_here,
                added.everywhere
            ),
            (McpState::Running, Some("a"), Some("box-a"), true, false)
        );
        assert_eq!(
            load_homes(&a_root.path().join("mcp"))
                .unwrap()
                .engine("remote"),
            Some("a")
        );
        // The entry itself stays as given: third-party readers see their own shape.
        let file: Value =
            serde_json::from_slice(&std::fs::read(a_root.path().join("mcp/remote.json")).unwrap())
                .unwrap();
        assert_eq!(file, entry);

        // Engine b holds the replicated files: listed with its home, not started, no tools.
        let b_root = crate::test_dir("mcp-home-add-b");
        let b = actor(b_root.path(), Some(engine("b")));
        for f in ["remote.json", HOMES] {
            std::fs::copy(
                a_root.path().join("mcp").join(f),
                b_root.path().join("mcp").join(f),
            )
            .unwrap();
        }
        b.ask(Reconcile).await.unwrap();
        let s = listed(&b, "remote").await;
        assert_eq!(
            (s.state, s.home_name.as_deref(), s.home_here, s.tools.len()),
            (McpState::Elsewhere, Some("box-a"), false, 0)
        );
        assert_eq!(
            b.ask(Failures("remote")).await.unwrap(),
            None,
            "never started"
        );
    }

    #[tokio::test]
    async fn only_the_home_starts_a_server_unless_it_runs_everywhere() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let root = crate::test_dir("mcp-home-place");
        let mcp = actor(root.path(), Some(engine("a")));
        missing(root.path(), "gone", &[]);
        homes(
            root.path(),
            "servers:\n  gone:\n    engine: b\n    name: box-b\n",
        );
        mcp.ask(Reconcile).await.unwrap();
        let s = listed(&mcp, "gone").await;
        assert_eq!(
            (s.state, s.home_name.as_deref(), s.home_here),
            (McpState::Elsewhere, Some("box-b"), false)
        );
        assert_eq!(
            mcp.ask(Failures("gone")).await.unwrap(),
            None,
            "never started"
        );

        let set = async |action| {
            mcp.ask(SetMcpHome {
                server: "gone".into(),
                action,
            })
            .await
            .unwrap();
            settled(&mcp, "gone").await;
            listed(&mcp, "gone").await
        };
        let s = set(McpHomeAction::RunEverywhere).await;
        assert_eq!((s.state, s.everywhere), (McpState::UnavailableHere, true));
        assert_eq!(
            s.reason.as_deref(),
            Some(format!("{MISSING} is not installed on box-a").as_str())
        );
        assert_eq!(mcp.ask(Failures("gone")).await.unwrap(), Some(1));
        assert_eq!(set(McpHomeAction::OffHere).await.state, McpState::OffHere);
        assert_eq!(mcp.ask(Failures("gone")).await.unwrap(), None);
        assert_eq!(
            set(McpHomeAction::OnHere).await.state,
            McpState::UnavailableHere
        );
        assert_eq!(
            set(McpHomeAction::OnlyHome).await.state,
            McpState::Elsewhere
        );
        let s = set(McpHomeAction::MoveHere).await;
        assert_eq!(
            (s.state, s.home.as_deref(), s.home_here, s.everywhere),
            (McpState::UnavailableHere, Some("a"), true, false)
        );
        assert_eq!(
            load_homes(&root.path().join("mcp")).unwrap().servers["gone"],
            Home {
                engine: Some("a".into()),
                name: Some("box-a".into()),
                everywhere: false,
                off: Vec::new(),
            }
        );

        // No mesh: a lone engine runs everything and has no homes to set.
        let lone_root = crate::test_dir("mcp-home-lone");
        let lone = actor(lone_root.path(), None);
        missing(lone_root.path(), "gone", &[]);
        homes(lone_root.path(), "servers:\n  gone:\n    engine: b\n");
        lone.ask(Reconcile).await.unwrap();
        settled(&lone, "gone").await;
        assert_eq!(listed(&lone, "gone").await.state, McpState::UnavailableHere);
        assert!(
            lone.ask(SetMcpHome {
                server: "gone".into(),
                action: McpHomeAction::MoveHere
            })
            .await
            .is_err()
        );
    }

    /// Hand-written and pre-187 files: the engine that last wrote the file's
    /// replica row claims it (no row = it appeared here); a peer's file waits
    /// for that peer's claim. One `home is` line per server and change.
    #[tokio::test]
    async fn homeless_servers_are_claimed_by_their_last_writer() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        use sqlx::ConnectOptions as _;
        let (lines, _log) = capture();
        let root = crate::test_dir("mcp-home-claim");
        let engine_a = replica::Engine::open(&root.path().join(replica::DB))
            .await
            .unwrap();
        let mut rows = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(root.path().join("mcp.sqlite"))
            .create_if_missing(true)
            .connect()
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE mcp (path TEXT PRIMARY KEY, bytes BLOB, mtime_ms INTEGER,
             deleted INTEGER NOT NULL DEFAULT 0, hlc TEXT)",
        )
        .execute(&mut rows)
        .await
        .unwrap();
        let row =
            async |rows: &mut sqlx::SqliteConnection, path: &str, origin: &replica::PeerId| {
                let hlc = replica::Hlc {
                    wall_ms: 1,
                    counter: 0,
                    origin: origin.clone(),
                };
                sqlx::query("INSERT OR REPLACE INTO mcp (path, hlc) VALUES (?, ?)")
                    .bind(path)
                    .bind(hlc.to_text())
                    .execute(rows)
                    .await
                    .unwrap();
            };
        let peer = replica::PeerId("replica-of-b".into());
        row(&mut rows, "mine.json", engine_a.origin()).await;
        row(&mut rows, "theirs.json", &peer).await;
        let mcp = actor(root.path(), Some(engine("a")));
        for name in ["local", "mine", "theirs"] {
            missing(root.path(), name, &[]);
        }
        mcp.ask(Reconcile).await.unwrap();
        mcp.ask(Reconcile).await.unwrap();
        let homes_now = load_homes(&root.path().join("mcp")).unwrap();
        assert_eq!(homes_now.engine("local"), Some("a"), "no row: written here");
        assert_eq!(homes_now.engine("mine"), Some("a"), "our row");
        assert_eq!(homes_now.engine("theirs"), None, "b claims its own");
        let s = listed(&mcp, "theirs").await;
        assert_eq!((s.state, s.home), (McpState::Elsewhere, None));
        assert_eq!(lines.count("mcp: local home is box-a"), 1);
        assert_eq!(lines.count("mcp: mine home is box-a"), 1);
        assert_eq!(lines.count("mcp: theirs home is not claimed yet"), 1);

        // b's claim replicates in; a later edit of `mine` on b does not move its home.
        let mut text = std::fs::read_to_string(root.path().join("mcp").join(HOMES)).unwrap();
        text.push_str("  theirs:\n    engine: b\n    name: box-b\n");
        homes(root.path(), &text);
        row(&mut rows, "mine.json", &peer).await;
        mcp.ask(Reconcile).await.unwrap();
        let homes_now = load_homes(&root.path().join("mcp")).unwrap();
        assert_eq!(homes_now.engine("theirs"), Some("b"));
        assert_eq!(homes_now.engine("mine"), Some("a"), "the first claim holds");
        assert_eq!(lines.count("mcp: theirs home is box-b"), 1);
        assert_eq!(lines.count("home is"), 4, "one line per server and change");
    }

    /// The xeus hot loop: a command missing here is `unavailable_here` after
    /// one start; reconciles (mirror writes, editors) start nothing; retries
    /// back off 30 s → 30 min; a changed entry retries at once; one log line.
    #[tokio::test(start_paused = true)]
    async fn missing_command_backs_off_without_a_hot_loop() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let (lines, _log) = capture();
        let root = crate::test_dir("mcp-home-enoent");
        let mcp = actor(root.path(), Some(engine("a")));
        missing(root.path(), "gone", &[]);
        homes(root.path(), "servers:\n  gone:\n    engine: a\n");
        let fails = async || mcp.ask(Failures("gone")).await.unwrap();
        let wait = |secs: u64| tokio::time::sleep(Duration::from_secs(secs));
        mcp.ask(Reconcile).await.unwrap();
        wait(1).await;
        assert_eq!(fails().await, Some(1));
        let s = listed(&mcp, "gone").await;
        assert_eq!(s.state, McpState::UnavailableHere);
        assert_eq!(
            s.reason,
            Some(format!("{MISSING} is not installed on box-a"))
        );
        for _ in 0..50 {
            mcp.tell(Reconcile).await.unwrap();
        }

        // One second past each due time; the next is due `delay` after the last.
        for (n, delay) in [30, 60, 120, 240, 480, 960, 1800, 1800, 1800]
            .into_iter()
            .enumerate()
        {
            wait(delay - 2).await;
            assert_eq!(
                fails().await,
                Some(n as u32 + 1),
                "early retry before {delay}s"
            );
            wait(2).await;
            assert_eq!(fails().await, Some(n as u32 + 2), "no retry after {delay}s");
        }

        // A changed entry starts at once, the count starts over.
        missing(root.path(), "gone", &["--v2"]);
        mcp.ask(Reconcile).await.unwrap();
        wait(1).await;
        assert_eq!(fails().await, Some(1));
        assert_eq!(
            lines.count("mcp server not available here"),
            1,
            "one line per state change, not per attempt"
        );
    }

    /// A hand-edit typo in `homes.yaml`: the last good homes stay in force,
    /// nothing is claimed or written over it, one line is logged, and the
    /// RPCs that would write it say why.
    #[tokio::test]
    async fn a_broken_homes_file_is_kept_and_never_written_over() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let (lines, _log) = capture();
        let root = crate::test_dir("mcp-home-broken");
        let mcp = actor(root.path(), Some(engine("a")));
        missing(root.path(), "gone", &[]);
        homes(
            root.path(),
            "servers:\n  gone:\n    engine: b\n    everywhere: true\n",
        );
        mcp.ask(Reconcile).await.unwrap();
        settled(&mcp, "gone").await;
        assert_eq!(listed(&mcp, "gone").await.state, McpState::UnavailableHere);

        let broken = "servers: [this is: not\n";
        homes(root.path(), broken);
        missing(root.path(), "fresh", &[]);
        for _ in 0..3 {
            mcp.ask(Reconcile).await.unwrap();
        }
        let on_disk = std::fs::read_to_string(root.path().join("mcp").join(HOMES)).unwrap();
        assert_eq!(on_disk, broken, "nothing claimed over it");
        let s = listed(&mcp, "gone").await;
        assert!(s.everywhere, "the last good homes stay in force");
        assert_eq!(listed(&mcp, "fresh").await.state, McpState::Elsewhere);
        let set = mcp
            .ask(SetMcpHome {
                server: "gone".into(),
                action: McpHomeAction::OnlyHome,
            })
            .await;
        assert!(format!("{set:?}").contains("is invalid"), "{set:?}");
        let add = mcp
            .ask(AddServer {
                name: "other".into(),
                entry: serde_json::json!({"command": MISSING}),
            })
            .await;
        assert!(format!("{add:?}").contains("is invalid"), "{add:?}");
        let rm = mcp
            .ask(RemoveServer {
                name: "fresh".into(),
            })
            .await;
        assert!(format!("{rm:?}").contains("is invalid"), "{rm:?}");
        assert!(
            root.path().join("mcp/fresh.json").exists(),
            "nothing removed"
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("mcp").join(HOMES)).unwrap(),
            broken
        );
        assert_eq!(lines.count("homes kept as they were"), 1);
        let problem = mcp.ask(Progress).await.unwrap().homes_problem;
        assert!(
            problem.is_some_and(|p| p.contains("homes.yaml is invalid")),
            "shown over RPC"
        );

        // Fixed: read again, and the homeless server is claimed.
        homes(
            root.path(),
            "servers:\n  gone:\n    engine: b\n    everywhere: true\n",
        );
        mcp.ask(Reconcile).await.unwrap();
        assert_eq!(lines.count("mcp homes: readable again"), 1);
        assert_eq!(
            load_homes(&root.path().join("mcp"))
                .unwrap()
                .engine("fresh"),
            Some("a")
        );
    }

    /// An unreadable replica is never "no row": nothing is claimed until it reads.
    #[tokio::test]
    async fn an_unreadable_replica_claims_nothing() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let (lines, _log) = capture();
        let root = crate::test_dir("mcp-home-locked");
        let mcp = actor(root.path(), Some(engine("a")));
        std::fs::write(root.path().join("mcp.sqlite"), b"not a database").unwrap();
        missing(root.path(), "theirs", &[]);
        mcp.ask(Reconcile).await.unwrap();
        mcp.ask(Reconcile).await.unwrap();
        assert!(
            !root.path().join("mcp").join(HOMES).exists(),
            "nothing claimed"
        );
        assert_eq!(listed(&mcp, "theirs").await.state, McpState::Elsewhere);
        assert_eq!(lines.count("mcp.sqlite unreadable"), 1);
        std::fs::remove_file(root.path().join("mcp.sqlite")).unwrap();
        mcp.ask(Reconcile).await.unwrap();
        assert_eq!(
            load_homes(&root.path().join("mcp"))
                .unwrap()
                .engine("theirs"),
            Some("a")
        );
    }

    static B_PAIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

    /// Engine `a`'s paired set: `b` while [`B_PAIRED`], else nobody.
    fn a_peers() -> Option<Vec<String>> {
        Some(if B_PAIRED.load(std::sync::atomic::Ordering::SeqCst) {
            vec!["b".to_owned()]
        } else {
            Vec::new()
        })
    }

    /// Sky's pair: mikrotik is homed on b. b unpaired: a runs it, writes
    /// nothing, says so once. b paired again: the home is b's as before.
    #[tokio::test]
    async fn an_unpaired_home_runs_here_unwritten_and_a_re_pair_restores_it() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let (lines, _log) = capture();
        let root = crate::test_dir("mcp-home-adopt");
        let mcp = actor_paired(root.path(), Some(engine("a")), a_peers);
        missing(root.path(), "mikrotik", &[]);
        let yaml = "servers:\n  mikrotik:\n    engine: b\n    name: box-b\n";
        homes(root.path(), yaml);
        let on_disk = || std::fs::read_to_string(root.path().join("mcp").join(HOMES)).unwrap();
        mcp.ask(Reconcile).await.unwrap();
        assert_eq!(listed(&mcp, "mikrotik").await.state, McpState::Elsewhere);

        B_PAIRED.store(false, std::sync::atomic::Ordering::SeqCst);
        mcp.ask(Reconcile).await.unwrap();
        settled(&mcp, "mikrotik").await;
        mcp.ask(Reconcile).await.unwrap();
        let s = listed(&mcp, "mikrotik").await;
        assert_eq!(
            (s.state, s.home.as_deref(), s.home_here),
            (McpState::UnavailableHere, Some("b"), false)
        );
        assert_eq!(on_disk(), yaml, "adopted at runtime only");
        assert_eq!(
            lines.count("mcp: mikrotik runs here while its home box-b is not paired"),
            1
        );

        B_PAIRED.store(true, std::sync::atomic::Ordering::SeqCst);
        mcp.ask(Reconcile).await.unwrap();
        let s = listed(&mcp, "mikrotik").await;
        assert_eq!(
            (s.state, s.home.as_deref()),
            (McpState::Elsewhere, Some("b"))
        );
        assert_eq!(
            mcp.ask(Failures("mikrotik")).await.unwrap(),
            None,
            "stopped here"
        );
        assert_eq!(on_disk(), yaml);
    }

    /// This engine's own lines of servers no file defines are dropped; a
    /// disabled entry keeps its line (and flags), a peer's line stays, and
    /// nothing is dropped while a file fails to parse.
    #[tokio::test]
    async fn own_lines_of_undefined_servers_are_dropped() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let root = crate::test_dir("mcp-home-prune");
        let mcp = actor(root.path(), Some(engine("a")));
        let entry =
            serde_json::json!({"mcpServers": {"paused": {"command": MISSING, "disabled": true}}});
        std::fs::write(root.path().join("mcp/paused.json"), entry.to_string()).unwrap();
        std::fs::write(root.path().join("mcp/broken.json"), "{ not json").unwrap();
        homes(
            root.path(),
            "servers:\n  stale:\n    engine: a\n  paused:\n    engine: a\n    everywhere: true\n  peers:\n    engine: b\n",
        );
        mcp.ask(Reconcile).await.unwrap();
        let h = load_homes(&root.path().join("mcp")).unwrap();
        assert_eq!(
            h.engine("stale"),
            Some("a"),
            "a file failed to parse: nothing dropped"
        );

        std::fs::remove_file(root.path().join("mcp/broken.json")).unwrap();
        mcp.ask(Reconcile).await.unwrap();
        let h = load_homes(&root.path().join("mcp")).unwrap();
        assert_eq!(
            (h.engine("stale"), h.engine("paused"), h.engine("peers")),
            (None, Some("a"), Some("b"))
        );
        assert!(
            h.servers["paused"].everywhere,
            "a disabled entry keeps its flags"
        );
    }

    struct NativeApp;

    #[async_trait::async_trait]
    impl crate::Tool for NativeApp {
        const NAME: &'static str = "app";
        const RISK: Risk = Risk::ReadOnly;
        const DIRECT: bool = true;
        type Args = Value;

        fn description(&self) -> String {
            "native app".into()
        }

        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("native:app"))
        }
    }

    struct NativeFoo;

    #[async_trait::async_trait]
    impl crate::Tool for NativeFoo {
        const NAME: &'static str = "foo";
        const RISK: Risk = Risk::ReadOnly;
        const DIRECT: bool = true;
        type Args = Value;

        fn description(&self) -> String {
            "native foo".into()
        }

        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("native:foo"))
        }
    }

    fn actor_with_registry(root: &Path) -> (ActorRef<ToolRegistry>, ActorRef<Mcp>) {
        std::fs::create_dir_all(root.join("mcp")).unwrap();
        let registry = crate::registry::tests::registry(Vec::new(), None);
        let mcp = Mcp::spawn(Mcp {
            state: State::default(),
            dir: root.join("mcp"),
            auth_dir: root.join("oauth"),
            registry: registry.clone(),
            policy: Policy::default(),
            allow_private_network: true,
            rt: Runtime::new(figment::Figment::new(), root.to_owned()),
            machine: None,
            origin: None,
            paired: || None,
        });
        (registry, mcp)
    }

    fn invoke_call(name: &str, session: runtime::SessionId) -> crate::ToolCall {
        crate::ToolCall {
            id: "c1".into(),
            name: name.into(),
            args: serde_json::json!({}),
            session,
            quiet: false,
        }
    }

    /// Forward race: `Mcp` starts before a later plugin (e.g. `AppPlugin`) registers
    /// native `app`, then an MCP server connects offering `app`. Native `app` must
    /// keep the bare name and the MCP tool must register as `<server>__app`.
    #[tokio::test]
    async fn native_registered_after_mcp_start_keeps_bare_name_and_prefixes_mcp_tool() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let root = crate::test_dir("mcp-shadow-forward");
        let (registry, mcp) = actor_with_registry(root.path());

        // Registered AFTER `Mcp` was spawned with an empty startup `natives` set.
        registry
            .ask(RegisterTool(Arc::new(NativeApp)))
            .await
            .unwrap();

        let spec = serve_mcp(TestServer {
            tool_name: Some("app"),
            read_only: true,
            ..TestServer::default()
        })
        .await;
        let Transport::Http { url, .. } = spec.transport else {
            unreachable!()
        };
        let added = mcp
            .ask(AddServer {
                name: "windows-build-b".into(),
                entry: serde_json::json!({"url": url}),
            })
            .await
            .unwrap();
        assert_eq!(added.tools.len(), 1);
        assert_eq!(added.tools[0].name, "app");
        assert_eq!(
            added.tools[0].registered.as_deref(),
            Some("windows-build-b__app")
        );

        assert_eq!(
            registry.ask(ToolSourceOf("app".into())).await.unwrap(),
            Some(ToolSource::native())
        );
        assert!(matches!(
            registry
                .ask(ToolSourceOf("windows-build-b__app".into()))
                .await
                .unwrap(),
            Some(ToolSource::Mcp { ref server, .. }) if server == "windows-build-b"
        ));

        let specs = registry.ask(ListTools(None)).await.unwrap();
        assert!(specs.iter().find(|s| s.name == "app").unwrap().direct);
        assert!(
            !specs
                .iter()
                .find(|s| s.name == "windows-build-b__app")
                .unwrap()
                .direct
        );

        let session = runtime::SessionId::new();
        assert_eq!(
            registry
                .ask(Invoke(invoke_call("app", session)))
                .await
                .unwrap()
                .content,
            "native:app"
        );
        assert_eq!(
            registry
                .ask(Invoke(invoke_call("windows-build-b__app", session)))
                .await
                .unwrap()
                .content,
            "echo:app"
        );
    }

    /// Reverse race: an MCP server connects first and takes bare `foo`, then a later
    /// plugin registers native `foo`. Native `foo` must take the bare slot and the
    /// displaced MCP tool must move to `<server>__foo` in both `ToolRegistry` and `Mcp`.
    #[tokio::test]
    async fn reverse_race_native_displaces_mcp_tool_and_updates_mcp_state() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let root = crate::test_dir("mcp-shadow-reverse");
        let (registry, mcp) = actor_with_registry(root.path());

        let spec = serve_mcp(TestServer {
            tool_name: Some("foo"),
            read_only: true,
            ..TestServer::default()
        })
        .await;
        let Transport::Http { url, .. } = spec.transport else {
            unreachable!()
        };
        let added = mcp
            .ask(AddServer {
                name: "srv".into(),
                entry: serde_json::json!({"url": url}),
            })
            .await
            .unwrap();
        assert_eq!(added.tools[0].registered.as_deref(), Some("foo"));
        assert!(matches!(
            registry.ask(ToolSourceOf("foo".into())).await.unwrap(),
            Some(ToolSource::Mcp { ref server, .. }) if server == "srv"
        ));

        registry
            .ask(RegisterTool(Arc::new(NativeFoo)))
            .await
            .unwrap();

        assert_eq!(
            registry.ask(ToolSourceOf("foo".into())).await.unwrap(),
            Some(ToolSource::native())
        );
        assert!(matches!(
            registry.ask(ToolSourceOf("srv__foo".into())).await.unwrap(),
            Some(ToolSource::Mcp { ref server, .. }) if server == "srv"
        ));

        let specs = registry.ask(ListTools(None)).await.unwrap();
        assert!(specs.iter().find(|s| s.name == "foo").unwrap().direct);
        assert!(!specs.iter().find(|s| s.name == "srv__foo").unwrap().direct);

        let info = listed(&mcp, "srv").await;
        assert_eq!(info.tools.len(), 1);
        assert_eq!(info.tools[0].name, "foo");
        assert_eq!(info.tools[0].registered.as_deref(), Some("srv__foo"));

        let session = runtime::SessionId::new();
        assert_eq!(
            registry
                .ask(Invoke(invoke_call("foo", session)))
                .await
                .unwrap()
                .content,
            "native:foo"
        );
        assert_eq!(
            registry
                .ask(Invoke(invoke_call("srv__foo", session)))
                .await
                .unwrap()
                .content,
            "echo:foo"
        );
    }

    /// Orphan cleanup, gating a server off, restarting it, or removing it after a
    /// collision must unregister only the MCP tool and never delete the native tool.
    #[tokio::test]
    async fn mcp_gate_off_and_remove_after_collision_never_unregisters_native() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let root = crate::test_dir("mcp-shadow-cleanup");
        let (registry, mcp) = actor_with_registry(root.path());

        let spec = serve_mcp(TestServer {
            tool_name: Some("app"),
            read_only: true,
            ..TestServer::default()
        })
        .await;
        let Transport::Http { url, .. } = spec.transport else {
            unreachable!()
        };
        mcp.ask(AddServer {
            name: "srv".into(),
            entry: serde_json::json!({"url": url}),
        })
        .await
        .unwrap();
        registry
            .ask(RegisterTool(Arc::new(NativeApp)))
            .await
            .unwrap();
        assert_eq!(
            listed(&mcp, "srv").await.tools[0].registered.as_deref(),
            Some("srv__app")
        );

        let session = runtime::SessionId::new();
        // Gate server off: MCP tool leaves, native `app` stays intact.
        mcp.ask(SetGate {
            server: "srv".into(),
            tool: None,
            gate: Some(Gate::Off),
        })
        .await
        .unwrap();
        assert_eq!(
            registry.ask(ToolSourceOf("srv__app".into())).await.unwrap(),
            None
        );
        assert_eq!(
            registry.ask(ToolSourceOf("app".into())).await.unwrap(),
            Some(ToolSource::native())
        );
        assert_eq!(
            registry
                .ask(Invoke(invoke_call("app", session)))
                .await
                .unwrap()
                .content,
            "native:app"
        );

        // Re-enable and restart: MCP comes back prefixed, native `app` stays intact.
        mcp.ask(SetGate {
            server: "srv".into(),
            tool: None,
            gate: None,
        })
        .await
        .unwrap();
        mcp.ask(StartServer { name: "srv".into() }).await.unwrap();
        assert_eq!(
            listed(&mcp, "srv").await.tools[0].registered.as_deref(),
            Some("srv__app")
        );
        mcp.ask(Restart { name: "srv".into() }).await.unwrap();
        mcp.ask(StartServer { name: "srv".into() }).await.unwrap();
        assert_eq!(
            registry.ask(ToolSourceOf("app".into())).await.unwrap(),
            Some(ToolSource::native())
        );
        assert!(matches!(
            registry.ask(ToolSourceOf("srv__app".into())).await.unwrap(),
            Some(ToolSource::Mcp { ref server, .. }) if server == "srv"
        ));

        // Remove server: MCP tool leaves, native `app` stays intact.
        mcp.ask(RemoveServer { name: "srv".into() }).await.unwrap();
        assert_eq!(
            registry.ask(ToolSourceOf("srv__app".into())).await.unwrap(),
            None
        );
        assert_eq!(
            registry.ask(ToolSourceOf("app".into())).await.unwrap(),
            Some(ToolSource::native())
        );
        assert_eq!(
            registry
                .ask(Invoke(invoke_call("app", session)))
                .await
                .unwrap()
                .content,
            "native:app"
        );
    }

    struct McpTestSecrets {
        vault: BTreeMap<String, String>,
        external: BTreeMap<String, Result<String, String>>,
    }

    impl McpTestSecrets {
        fn new() -> Self {
            Self {
                vault: BTreeMap::new(),
                external: BTreeMap::new(),
            }
        }

        fn vault(mut self, k: &str, v: &str) -> Self {
            self.vault.insert(k.to_owned(), v.to_owned());
            self
        }

        fn external_ok(mut self, placeholder: &str, v: &str) -> Self {
            self.external
                .insert(placeholder.to_owned(), Ok(v.to_owned()));
            self
        }

        fn external_err(mut self, placeholder: &str, err: &str) -> Self {
            self.external
                .insert(placeholder.to_owned(), Err(err.to_owned()));
            self
        }

        fn expand_str(
            &self,
            s: &str,
            fetched: &crate::secrets::Fetched,
        ) -> Result<(String, usize), String> {
            let mut out = String::with_capacity(s.len());
            let mut rest = s;
            let mut count = 0usize;
            while let Some(start) = rest.find("{{secret:") {
                out.push_str(&rest[..start]);
                let after = &rest[start..];
                let Some(end) = after.find("}}") else {
                    out.push_str(after);
                    return Ok((out, count));
                };
                let token = &after[..end + 2];
                let name = &after["{{secret:".len()..end];
                if name.contains('/') {
                    let val = fetched.get(token).ok_or_else(|| {
                        format!("{token} was not resolved: external secrets not fetched")
                    })?;
                    out.push_str(val);
                    count += 1;
                } else {
                    let val = self
                        .vault
                        .get(name)
                        .ok_or_else(|| format!("unknown secret {name}"))?;
                    out.push_str(val);
                    count += 1;
                }
                rest = &after[end + 2..];
            }
            out.push_str(rest);
            Ok((out, count))
        }

        fn walk_expand(
            &self,
            v: &mut Value,
            fetched: &crate::secrets::Fetched,
        ) -> Result<usize, String> {
            match v {
                Value::String(s) if s.contains("{{secret:") => {
                    let (expanded, n) = self.expand_str(s, fetched)?;
                    *s = expanded;
                    Ok(n)
                }
                Value::Array(a) => {
                    let mut n = 0;
                    for item in a {
                        n += self.walk_expand(item, fetched)?;
                    }
                    Ok(n)
                }
                Value::Object(o) => {
                    let mut n = 0;
                    for item in o.values_mut() {
                        n += self.walk_expand(item, fetched)?;
                    }
                    Ok(n)
                }
                _ => Ok(0),
            }
        }
    }

    impl crate::secrets::Secrets for McpTestSecrets {
        fn expand(&self, args: &mut Value) -> Result<usize, String> {
            self.walk_expand(args, &crate::secrets::Fetched::default())
        }

        fn expand_with(
            &self,
            args: &mut Value,
            fetched: &crate::secrets::Fetched,
        ) -> Result<usize, String> {
            self.walk_expand(args, fetched)
        }

        fn resolve_external_mcp<'a>(
            &'a self,
            args: &'a Value,
        ) -> futures::future::BoxFuture<'a, Result<crate::secrets::Fetched, String>> {
            fn collect(v: &Value, out: &mut Vec<String>) {
                match v {
                    Value::String(s) => {
                        let mut rest = s.as_str();
                        while let Some(start) = rest.find("{{secret:") {
                            let after = &rest[start..];
                            let Some(end) = after.find("}}") else {
                                break;
                            };
                            let token = &after[..end + 2];
                            let inner = &after["{{secret:".len()..end];
                            if inner.contains('/') {
                                out.push(token.to_owned());
                            }
                            rest = &after[end + 2..];
                        }
                    }
                    Value::Array(a) => a.iter().for_each(|x| collect(x, out)),
                    Value::Object(o) => o.values().for_each(|x| collect(x, out)),
                    _ => {}
                }
            }
            let mut refs = Vec::new();
            collect(args, &mut refs);
            let mut fetched = crate::secrets::Fetched::default();
            let mut err = None;
            for r in refs {
                match self.external.get(&r) {
                    Some(Ok(val)) => fetched.insert(r, zeroize::Zeroizing::new(val.clone())),
                    Some(Err(e)) => {
                        err = Some(e.clone());
                        break;
                    }
                    None => {
                        err = Some(format!("unknown external reference {r}"));
                        break;
                    }
                }
            }
            Box::pin(async move {
                match err {
                    Some(e) => Err(e),
                    None => Ok(fetched),
                }
            })
        }

        fn redact<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
            std::borrow::Cow::Borrowed(text)
        }

        fn redact_value(&self, _: &mut Value) {}
    }

    /// Bug 1 regression: `add_mcp_server` must not expand `{{secret:...}}` before
    /// writing `mcp/<name>.json`. The placeholder stays on disk and is expanded
    /// only in memory at connect time.
    #[tokio::test]
    async fn add_mcp_server_keeps_placeholder_on_disk_and_expands_at_connect() {
        let _grants = secrets::test_grants_read();
        const _: () = assert!(
            !<tools::AddMcpServer as crate::Tool>::CONSUMES_SECRETS,
            "AddMcpServer must not expand secrets in tool args before writing mcp/<name>.json"
        );
        let secret_val = "s3cret-$HOME-token";
        let _guard = crate::secrets::test_override(Arc::new(
            McpTestSecrets::new().vault("api_tok", secret_val),
        ));

        let seen_auth: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        let seen_auth_mw = seen_auth.clone();
        let svc = rmcp::transport::StreamableHttpService::new(
            || {
                Ok(TestServer {
                    tool_name: Some("ping"),
                    read_only: true,
                    ..TestServer::default()
                })
            },
            Arc::new(
                rmcp::transport::streamable_http_server::session::local::LocalSessionManager::default(),
            ),
            rmcp::transport::StreamableHttpServerConfig::default(),
        );
        let app = axum::Router::new()
            .route_service("/mcp", svc)
            .layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let seen = seen_auth_mw.clone();
                    async move {
                        if let Some(h) = req
                            .headers()
                            .get(reqwest::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                        {
                            *seen.lock().unwrap() = Some(h.to_owned());
                        }
                        next.run(req).await
                    }
                },
            ));
        let spec = serve_http(app).await;
        let Transport::Http { url, .. } = spec.transport else {
            unreachable!()
        };

        let root = crate::test_dir("mcp-add-secret");
        std::fs::create_dir_all(root.path().join("mcp")).unwrap();
        let policy = Policy {
            destructive: crate::PolicyAction::Allow,
            ..Policy::default()
        };
        let registry = crate::registry::tests::registry_with(
            vec![Arc::new(tools::AddMcpServer)],
            None,
            policy,
            None,
        );
        let mcp = Mcp::spawn(Mcp {
            state: State::default(),
            dir: root.path().join("mcp"),
            auth_dir: root.path().join("oauth"),
            registry: registry.clone(),
            policy: Policy::default(),
            allow_private_network: true,
            rt: Runtime::new(figment::Figment::new(), root.path().to_owned()),
            machine: None,
            origin: None,
            paired: || None,
        });
        registry.register(crate::REGISTRY_ACTOR).unwrap();
        mcp.register(crate::MCP_ACTOR).unwrap();

        let session = runtime::SessionId::new();
        let out = registry
            .ask(Invoke(crate::ToolCall {
                id: "add-1".into(),
                name: "add_mcp_server".into(),
                args: serde_json::json!({
                    "name": "sec-srv",
                    "url": url,
                    "headers": {
                        "Authorization": "Bearer {{secret:api_tok}}"
                    }
                }),
                session,
                quiet: false,
            }))
            .await
            .unwrap();
        assert!(!out.is_error, "add_mcp_server failed: {}", out.content);

        let on_disk = std::fs::read_to_string(root.path().join("mcp/sec-srv.json")).unwrap();
        assert!(
            on_disk.contains("{{secret:api_tok}}"),
            "placeholder must remain on disk: {on_disk}"
        );
        assert!(
            !on_disk.contains(secret_val),
            "plaintext secret must never be written to disk: {on_disk}"
        );
        assert_eq!(
            seen_auth.lock().unwrap().as_deref(),
            Some("Bearer s3cret-$HOME-token"),
            "secret must expand at connect time without shell-mangling $HOME"
        );

        mcp.kill();
        registry.kill();
    }

    /// Bug 2 regression (shell path AND iOS pure-Rust `expand_env_vars` path):
    /// secret values containing `$VAR`, `${VAR:-x}`, `$(cmd)`, backticks, `\$`,
    /// or heredoc terminators must never be expanded by the shell or iOS env
    /// pass, and env/command outputs must not inject `{{secret:...}}` lookups.
    #[tokio::test]
    async fn expand_keeps_secret_values_out_of_shell_and_ios_env_passes() {
        // SAFETY: test-only unique env vars, set before reading below.
        unsafe {
            std::env::set_var("THEUTH_MCP_SEC_ENV", "outer_val");
            std::env::set_var("THEUTH_MCP_SEC_INJECT", "{{secret:tricky}}");
        }
        let tricky_secret = "p$THEUTH_MCP_SEC_ENV-${THEUTH_MCP_SEC_ENV:-fb}-$(echo PWNED)-`echo PWNED2`-\\$raw\n__theuth_mcp__\necho PWNED3";
        let _guard = crate::secrets::test_override(Arc::new(
            McpTestSecrets::new().vault("tricky", tricky_secret),
        ));

        // 1. Secret alone: never touches shell or env expansion.
        assert_eq!(
            expand("Bearer {{secret:tricky}}").await.unwrap(),
            format!("Bearer {tricky_secret}")
        );
        assert_eq!(
            expand_ios("Bearer {{secret:tricky}}").await.unwrap(),
            format!("Bearer {tricky_secret}")
        );

        // 2. Mixed env var + escaped dollar + secret: outer env expands, secret stays verbatim.
        let mixed = "pre=${THEUTH_MCP_SEC_ENV} \\$lit tok={{secret:tricky}}";
        let want_mixed = format!("pre=outer_val $lit tok={tricky_secret}");
        assert_eq!(expand(mixed).await.unwrap(), want_mixed);
        assert_eq!(expand_ios(mixed).await.unwrap(), want_mixed);

        // 3. Env var whose value looks like a placeholder must NOT trigger secret expansion.
        assert_eq!(
            expand("$THEUTH_MCP_SEC_INJECT").await.unwrap(),
            "{{secret:tricky}}"
        );
        assert_eq!(
            expand_ios("$THEUTH_MCP_SEC_INJECT").await.unwrap(),
            "{{secret:tricky}}"
        );
        assert_eq!(
            expand("$THEUTH_MCP_SEC_INJECT {{secret:tricky}}")
                .await
                .unwrap(),
            format!("{{{{secret:tricky}}}} {tricky_secret}")
        );
        assert_eq!(
            expand_ios("$THEUTH_MCP_SEC_INJECT {{secret:tricky}}")
                .await
                .unwrap(),
            format!("{{{{secret:tricky}}}} {tricky_secret}")
        );

        // 4. Unbraced $VAR immediately adjacent to a placeholder (and literal dots)
        // must terminate $VAR cleanly without merging into the sentinel.
        let adjacent = "$THEUTH_MCP_SEC_ENV{{secret:tricky}}";
        let want_adjacent = format!("outer_val{tricky_secret}");
        assert_eq!(expand(adjacent).await.unwrap(), want_adjacent);
        assert_eq!(expand_ios(adjacent).await.unwrap(), want_adjacent);

        let dotted = "$THEUTH_MCP_SEC_ENV.{{secret:tricky}}.tail";
        let want_dotted = format!("outer_val.{tricky_secret}.tail");
        assert_eq!(expand(dotted).await.unwrap(), want_dotted);
        assert_eq!(expand_ios(dotted).await.unwrap(), want_dotted);

        // 5. Fallback `${VAR:-{{secret:...}}}` resolves only when the fallback branch is taken.
        let taken = "${THEUTH_MCP_SEC_DEFINITELY_UNSET:-{{secret:tricky}}}";
        assert_eq!(expand(taken).await.unwrap(), tricky_secret);
        assert_eq!(expand_ios(taken).await.unwrap(), tricky_secret);

        let untaken = "${THEUTH_MCP_SEC_ENV:-{{secret:missing_fallback}}}";
        assert_eq!(expand(untaken).await.unwrap(), "outer_val");
        assert_eq!(expand_ios(untaken).await.unwrap(), "outer_val");
    }

    /// Bug 3 regression: OAuth fields (`client_id`, `client_secret`, `scopes`,
    /// `redirect_uri`) and the `McpLogin` server `url` must go through `expand()`.
    #[tokio::test]
    async fn oauth_fields_and_login_expand_secrets_and_env_vars() {
        let _grants = secrets::test_grants_read();
        // SAFETY: test-only unique env var, set before reading below.
        unsafe { std::env::set_var("THEUTH_MCP_OAUTH_PORT", "8765") };
        let _guard = crate::secrets::test_override(Arc::new(
            McpTestSecrets::new()
                .vault("oauth_id", "cid-$THEUTH_MCP_OAUTH_PORT")
                .vault("oauth_secret", "csec-$(echo nope)")
                .vault("oauth_scope", "read:all")
                .external_ok("{{secret:aws/prod/oauth#secret}}", "ext-csec"),
        ));

        let raw = OauthClient {
            client_id: Some("{{secret:oauth_id}}".into()),
            client_secret: Some("{{secret:oauth_secret}}:{{secret:aws/prod/oauth#secret}}".into()),
            scopes: vec!["{{secret:oauth_scope}}".into(), "openid".into()],
            redirect_uri: Some("http://127.0.0.1:${THEUTH_MCP_OAUTH_PORT}/callback".into()),
        };
        let expanded = raw.expand().await.unwrap();
        assert_eq!(
            expanded.client_id.as_deref(),
            Some("cid-$THEUTH_MCP_OAUTH_PORT")
        );
        assert_eq!(
            expanded.client_secret.as_deref(),
            Some("csec-$(echo nope):ext-csec")
        );
        assert_eq!(expanded.scopes, vec!["read:all", "openid"]);
        assert_eq!(
            expanded.redirect_uri.as_deref(),
            Some("http://127.0.0.1:8765/callback")
        );
        assert_eq!(
            expanded.redirect().unwrap(),
            (8765, Some("http://127.0.0.1:8765/callback".into()))
        );

        // `McpLogin` routes both `url` and `oauth.*` through `expand()`: an
        // unknown secret fails login immediately instead of sending literal
        // placeholders to the OAuth server.
        let root = crate::test_dir("mcp-oauth-expand");
        let mcp = actor(root.path(), None);
        std::fs::write(
            root.path().join("mcp/oauth-bad-secret.json"),
            serde_json::json!({
                "url": "https://auth.example/mcp",
                "oauth": {
                    "client_id": "id",
                    "client_secret": "{{secret:missing_oauth_secret}}"
                }
            })
            .to_string(),
        )
        .unwrap();
        let err = mcp
            .ask(McpLogin {
                server: "oauth-bad-secret".into(),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("missing_oauth_secret"),
            "expected oauth.client_secret expansion error, got: {err}"
        );

        std::fs::write(
            root.path().join("mcp/oauth-bad-url.json"),
            serde_json::json!({
                "url": "https://{{secret:missing_oauth_host}}.example/mcp"
            })
            .to_string(),
        )
        .unwrap();
        let err = mcp
            .ask(McpLogin {
                server: "oauth-bad-url".into(),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("missing_oauth_host"),
            "expected login url expansion error, got: {err}"
        );
    }

    /// Bug 4 regression (tools side): `mcp::expand` resolves `aws/CONN/NAME` and
    /// `bw/CONN/ITEM#field` references via `secrets::resolve_external_mcp` and
    /// surfaces policy rejections (e.g. `mcp_config_refs` disabled).
    #[tokio::test]
    async fn expand_resolves_external_mcp_refs_and_respects_policy_errors() {
        let _guard = crate::secrets::test_override(Arc::new(
            McpTestSecrets::new()
                .external_ok("{{secret:aws/prod/api_key}}", "aws-$val")
                .external_ok("{{secret:bw/personal/item-1#password}}", "bw-$(safe)")
                .external_err(
                    "{{secret:aws/blocked/secret}}",
                    "aws/blocked is not enabled for MCP config references: turn on mcp_config_refs",
                ),
        ));

        assert_eq!(
            expand("Bearer {{secret:aws/prod/api_key}}").await.unwrap(),
            "Bearer aws-$val"
        );
        assert_eq!(
            expand("pass={{secret:bw/personal/item-1#password}}")
                .await
                .unwrap(),
            "pass=bw-$(safe)"
        );
        let err = expand("Bearer {{secret:aws/blocked/secret}}")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("mcp_config_refs"),
            "expected mcp_config_refs error, got: {err}"
        );
    }

    #[test]
    fn entry_parses_per_server_timeout_secs() {
        let json = serde_json::json!({
            "mcpServers": {
                "a": { "url": "https://a.example/mcp", "timeout_secs": 300 },
                "b": { "command": "foo", "timeout": 90 },
                "c": { "url": "https://c.example/mcp", "timeout_secs": 0 },
                "d": { "url": "https://d.example/mcp" }
            }
        });
        let map: BTreeMap<String, ServerSpec> = parse_file("t", &json).into_iter().collect();
        assert_eq!(map["a"].timeout, Some(Duration::from_secs(300)));
        assert_eq!(map["b"].timeout, Some(Duration::from_secs(90)));
        assert_eq!(map["c"].timeout, None);
        assert_eq!(map["d"].timeout, None);
    }

    #[tokio::test]
    async fn m6_close_session_env_mcp_bumps_hidden_epoch_and_advances_pool_generation() {
        let root = crate::test_dir("mcp-m6-close");
        let (registry, mcp) = actor_with_registry(root.path());
        let session = runtime::SessionId::new();

        let epoch_before = registry.ask(crate::HiddenEpoch).await.unwrap();
        let closed = mcp.ask(CloseSessionEnvMcp { session }).await.unwrap();
        assert_eq!(closed, 0);
        let epoch_after = registry.ask(crate::HiddenEpoch).await.unwrap();
        assert!(
            epoch_after > epoch_before,
            "CloseSessionEnvMcp must bump registry HiddenEpoch ({epoch_before} -> {epoch_after})"
        );

        // Pool generation advances on close_session so stale in-flight connects cannot populate.
        let pool = EnvMcpPool::default();
        assert_eq!(pool.generation_of(session).await, 0);
        assert_eq!(pool.close_session(session).await, 0);
        assert_eq!(pool.generation_of(session).await, 1);
    }

    #[tokio::test]
    async fn mcp_suggested_profile_creates_offer_until_accept_or_dismiss() {
        let root = crate::test_dir("mcp-suggested-profile-offer");
        let mcp_dir = root.path().join("mcp");
        std::fs::create_dir_all(&mcp_dir).unwrap();

        // 1. An `mcp/*.json` server entry carrying `suggested_profile`.
        std::fs::write(
            mcp_dir.join("k8s-ops.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "url": "http://127.0.0.1:1/mcp",
                "suggested_profile": {
                    "name": "k8s-operator",
                    "description": "Cluster operations with Kubernetes MCP",
                    "groups": {
                        "shell": "included",
                        "files": "on_request"
                    },
                    "mcp": ["mcp:k8s-ops"]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        // 2. An `mcp/config.yaml` entry carrying `suggested_profile` for another server.
        std::fs::write(
            mcp_dir.join("config.yaml"),
            "servers:\n\
             \x20 k8s-ops:\n\
             \x20   risk: off\n\
             \x20 argocd:\n\
             \x20   risk: off\n\
             \x20   suggested_profile:\n\
             \x20     name: argocd-deploy\n\
             \x20     description: ArgoCD deployment profile\n\
             \x20     groups:\n\
             \x20       files: included\n\
             \x20     mcp:\n\
             \x20       - mcp:argocd\n",
        )
        .unwrap();

        // Reconcile via the real `Mcp` actor on startup/load.
        let (registry, mcp) = actor_with_registry(root.path());
        // Install an existing session loadout to verify it is untouched by offer creation.
        let session = runtime::SessionId::new();
        let initial_loadout = crate::profiles::resolve_for_subject(
            root.path(),
            crate::SessionSubject::Scoped,
            Some(&["minimal".into()]),
            &[],
            &[],
            1_000,
        )
        .unwrap();
        registry
            .ask(crate::SetLoadout {
                session,
                loadout: Some(initial_loadout.clone()),
            })
            .await
            .unwrap();

        mcp.tell(Reconcile).await.unwrap();
        // Wait for Reconcile to finish by making a synchronous ask to the same actor.
        let _ = mcp.ask(ListServers { session: None }).await.unwrap();

        // Both MCP sources created pending offers, NEVER applied silently.
        let offers = crate::profiles::list_profile_offers(root.path()).unwrap();
        assert_eq!(offers.len(), 2, "expected 2 MCP offers, got {offers:?}");
        let k8s_offer = offers
            .iter()
            .find(|o| o.source == "mcp:k8s-ops")
            .expect("mcp:k8s-ops offer");
        let argo_offer = offers
            .iter()
            .find(|o| o.source == "mcp:argocd")
            .expect("mcp:argocd offer");
        assert_eq!(k8s_offer.profile.name, "k8s-operator");
        assert_eq!(argo_offer.profile.name, "argocd-deploy");

        // Profiles and session loadouts are completely unchanged until accept.
        assert!(crate::profiles::load_profile(root.path(), "k8s-operator").is_err());
        assert!(crate::profiles::load_profile(root.path(), "argocd-deploy").is_err());
        assert_eq!(
            registry.ask(crate::GetLoadout(session)).await.unwrap(),
            Some(initial_loadout.clone())
        );

        // Accepting creates the profile via the `profile_put` path and removes the offer.
        let accepted =
            crate::profiles::accept_profile_offer(root.path(), &k8s_offer.id, None).unwrap();
        assert_eq!(accepted.name, "k8s-operator");
        assert_eq!(
            crate::profiles::load_profile(root.path(), "k8s-operator").unwrap(),
            accepted
        );
        let entries = crate::profiles::list_profile_entries(root.path()).unwrap();
        let k8s_entry = entries
            .iter()
            .find(|e| e.profile.name == "k8s-operator")
            .unwrap();
        assert!(!k8s_entry.builtin);
        assert_eq!(k8s_entry.source, crate::ProfileSource::Offer);

        // Dismissing removes the offer, leaves no profile, and prevents re-offering on reload.
        crate::profiles::dismiss_profile_offer(root.path(), &argo_offer.id).unwrap();
        assert!(crate::profiles::load_profile(root.path(), "argocd-deploy").is_err());
        assert!(
            crate::profiles::list_profile_offers(root.path())
                .unwrap()
                .is_empty()
        );

        // Reconciling again must NOT re-offer either the accepted or dismissed offer.
        mcp.tell(Reconcile).await.unwrap();
        let _ = mcp.ask(ListServers { session: None }).await.unwrap();
        assert!(
            crate::profiles::list_profile_offers(root.path())
                .unwrap()
                .is_empty(),
            "accepted/dismissed MCP offers must not be re-offered for the same source+content"
        );
        // Existing session loadout is still untouched.
        assert_eq!(
            registry.ask(crate::GetLoadout(session)).await.unwrap(),
            Some(initial_loadout)
        );
    }

    #[test]
    fn malformed_suggested_profile_does_not_reset_other_servers_risk_gates() {
        let root = crate::test_dir("mcp-malformed-suggested-profile-gates");
        let mcp_dir = root.path().join("mcp");
        std::fs::create_dir_all(&mcp_dir).unwrap();

        std::fs::write(
            mcp_dir.join("config.yaml"),
            "servers:\n\
             \x20 broken:\n\
             \x20   risk: read_only\n\
             \x20   suggested_profile:\n\
             \x20     name: bad-profile\n\
             \x20     groups:\n\
             \x20       files: not_a_valid_group_state\n\
             \x20 critical:\n\
             \x20   risk: destructive\n\
             \x20   tools:\n\
             \x20     drop_table: off\n\
             \x20 healthy:\n\
             \x20   risk: mutating\n\
             \x20   suggested_profile:\n\
             \x20     name: healthy-ops\n\
             \x20     groups:\n\
             \x20       files: included\n",
        )
        .unwrap();

        // Another server's risk gates (and the broken server's own risk gate) must still be honoured.
        assert_eq!(
            gate_for(&mcp_dir, "critical", "list_tables"),
            Some(Gate::Destructive)
        );
        assert_eq!(
            gate_for(&mcp_dir, "critical", "drop_table"),
            Some(Gate::Off)
        );
        assert_eq!(gate_for(&mcp_dir, "broken", "ping"), Some(Gate::ReadOnly));
        assert_eq!(gate_for(&mcp_dir, "healthy", "run"), Some(Gate::Mutating));

        // Per-server offer scan ignores only the malformed `suggested_profile` and still records valid ones.
        scan_mcp_suggested_profiles(root.path());
        let offers = crate::profiles::list_profile_offers(root.path()).unwrap();
        assert_eq!(
            offers.len(),
            1,
            "expected only healthy offer, got {offers:?}"
        );
        assert_eq!(offers[0].source, "mcp:healthy");
        assert_eq!(offers[0].profile.name, "healthy-ops");
    }

    #[tokio::test]
    async fn sec_gate_off_blocks_resolve_app_tool() {
        let dir = crate::test_dir("mcp-app-gate-off");
        std::fs::create_dir_all(dir.path().join("mcp")).unwrap();
        std::fs::write(
            dir.path().join("mcp/demo.json"),
            r#"{"url":"http://127.0.0.1:1/mcp"}"#,
        )
        .unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let reg = crate::registry::tests::registry(Vec::new(), None);

        // Connect an in-process mock MCP server exposing an app-callable tool.
        let (srv_transport, cli_transport) = tokio::io::duplex(64 * 1024);
        #[derive(Clone)]
        struct OneAppTool;
        impl rmcp::ServerHandler for OneAppTool {
            async fn list_tools(
                &self,
                _req: Option<rmcp::model::PaginatedRequestParams>,
                _ctx: rmcp::service::RequestContext<rmcp::RoleServer>,
            ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
                let mut t = rmcp::model::Tool::new(
                    "chart_query",
                    "query",
                    Arc::new(rmcp::model::JsonObject::new()),
                );
                let mut meta = serde_json::Map::new();
                meta.insert(
                    "ui".into(),
                    serde_json::json!({ "visibility": ["model", "app"] }),
                );
                t.meta = Some(rmcp::model::MetaObject(meta));
                Ok(rmcp::model::ListToolsResult::with_all_items(vec![t]))
            }
        }
        let srv_task = tokio::spawn(async move {
            if let Ok(running) = rmcp::ServiceExt::serve(OneAppTool, srv_transport).await {
                let _ = running.waiting().await;
            }
        });
        let service = Arc::new(
            rmcp::ServiceExt::serve(client::McpClientHandler::new("demo".into()), cli_transport)
                .await
                .unwrap(),
        );
        let remote = service.list_all_tools().await.unwrap();

        let mut app_tools = BTreeMap::new();
        app_tools.insert("chart_query".into(), apps::parse_tool_meta(&remote[0]));
        let mut tools_map = BTreeMap::new();
        tools_map.insert("chart_query".into(), "chart_query".into());

        let mut state = State::default();
        state.running.insert(
            "demo".into(),
            Running {
                spec: ServerSpec {
                    transport: Transport::Http {
                        url: "http://127.0.0.1:1/mcp".into(),
                        headers: BTreeMap::new(),
                        oauth: None,
                        allow_private_network: None,
                    },
                    timeout: None,
                },
                service,
                remote,
                tools: tools_map,
                app_tools,
            },
        );
        let actor = Mcp::spawn(Mcp {
            rt,
            dir: dir.path().join("mcp"),
            auth_dir: dir.path().join("oauth"),
            registry: reg,
            policy: Policy::default(),
            allow_private_network: true,
            machine: None,
            origin: None,
            paired: || None,
            state,
        });

        // Enabled -> resolves cleanly.
        let ok = actor
            .ask(ResolveAppTool {
                server: "demo".into(),
                remote_tool: "chart_query".into(),
            })
            .await
            .unwrap();
        assert_eq!(ok, "chart_query");

        // Per-tool Gate::Off -> blocked.
        let _ = std::fs::create_dir_all(dir.path().join("mcp"));
        actor
            .ask(SetGate {
                server: "demo".into(),
                tool: Some("chart_query".into()),
                gate: Some(Gate::Off),
            })
            .await
            .unwrap();
        let err = actor
            .ask(ResolveAppTool {
                server: "demo".into(),
                remote_tool: "chart_query".into(),
            })
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("disabled"),
            "expected disabled error: {err}"
        );

        // Server-wide Gate::Off -> blocked even after clearing per-tool gate.
        actor
            .ask(SetGate {
                server: "demo".into(),
                tool: Some("chart_query".into()),
                gate: None,
            })
            .await
            .unwrap();
        actor
            .ask(SetGate {
                server: "demo".into(),
                tool: None,
                gate: Some(Gate::Off),
            })
            .await
            .unwrap();
        let err = actor
            .ask(ResolveAppTool {
                server: "demo".into(),
                remote_tool: "chart_query".into(),
            })
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("disabled"),
            "expected server disabled error: {err}"
        );
        srv_task.abort();
    }

    /// An MCP OAuth login against a mock IdP (discovery, registration, authorize redirecting to
    /// the loopback with a code, token endpoint), once with the browser tile and once with the
    /// system browser (`oauth_in_tile` off).
    mod login_tile {
        use std::sync::Mutex as StdMutex;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        use axum::extract::Query;
        use axum::response::Redirect;
        use axum::routing::{get, post};
        use axum::{Json, Router};

        use super::super::oauth::tests::MemGrants;
        use super::*;

        /// The host the engine would install, plus a client that follows the URL it is given.
        #[derive(Default)]
        struct Host {
            wanted: AtomicBool,
            tile_urls: StdMutex<Vec<String>>,
            system_urls: StdMutex<Vec<String>>,
            phases: StdMutex<Vec<::oauth::Phase>>,
        }

        #[async_trait::async_trait]
        impl ::oauth::TileHost for Host {
            async fn wanted(&self) -> bool {
                self.wanted.load(Ordering::SeqCst)
            }

            async fn emit(
                &self,
                flow: &::oauth::tile::FlowInfo,
                phase: ::oauth::Phase,
                _note: Option<&str>,
            ) -> bool {
                if phase == ::oauth::Phase::Open {
                    self.tile_urls.lock().unwrap().push(flow.url.clone());
                    browse(flow.url.clone());
                }
                self.phases.lock().unwrap().push(phase);
                true
            }

            fn open_system(&self, url: &str) {
                self.system_urls.lock().unwrap().push(url.to_owned());
                browse(url.to_owned());
            }
        }

        /// The browser: follows the authorize URL's redirect to the loopback.
        fn browse(url: String) {
            tokio::spawn(async move {
                let _ = reqwest::get(url).await;
            });
        }

        /// Tests here share the process-wide host.
        static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

        /// A mock IdP and MCP resource on one origin; returns it and the token endpoint's hits.
        async fn idp() -> (String, Arc<AtomicUsize>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let base = format!("http://{addr}");
            let hits = Arc::new(AtomicUsize::new(0));
            let token_hits = Arc::clone(&hits);
            let meta = serde_json::json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "registration_endpoint": format!("{base}/register"),
                "response_types_supported": ["code"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["none"],
            });
            let app = Router::new()
                .route(
                    "/.well-known/oauth-authorization-server",
                    get(move || {
                        let meta = meta.clone();
                        async move { Json(meta) }
                    }),
                )
                .route(
                    "/register",
                    post(|Json(req): Json<serde_json::Value>| async move {
                        Json(serde_json::json!({
                            "client_id": "mock-client",
                            "redirect_uris": req["redirect_uris"],
                            "token_endpoint_auth_method": "none",
                        }))
                    }),
                )
                .route(
                    "/authorize",
                    get(|Query(q): Query<HashMap<String, String>>| async move {
                        let mut back = reqwest::Url::parse(&q["redirect_uri"]).unwrap();
                        back.query_pairs_mut()
                            .append_pair("code", "mock-code")
                            .append_pair("state", &q["state"]);
                        Redirect::to(back.as_str())
                    }),
                )
                .route(
                    "/token",
                    post(move || {
                        let hits = Arc::clone(&token_hits);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({
                                "access_token": "mock-access",
                                "token_type": "Bearer",
                                "expires_in": 3600,
                                "refresh_token": "mock-refresh",
                            }))
                        }
                    }),
                );
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            (base, hits)
        }

        /// Log in to `name` against a fresh mock IdP; the vault row the token lands in.
        async fn login(name: &str, in_tile: bool) -> (Arc<Host>, Arc<MemGrants>, Arc<AtomicUsize>) {
            let host = Arc::new(Host::default());
            host.wanted.store(in_tile, Ordering::SeqCst);
            ::oauth::set_host(Some(host.clone()));
            let grants = Arc::new(MemGrants::default());
            let _grants_guard = crate::secrets::test_grants_override(grants.clone()).with_hub(true);
            let _secrets = crate::secrets::test_secrets_read();
            let (base, hits) = idp().await;
            let root = crate::test_dir("mcp-login-tile");
            let mcp = actor(root.path(), None);
            std::fs::write(
                root.path().join(format!("mcp/{name}.json")),
                serde_json::json!({ "url": format!("{base}/mcp") }).to_string(),
            )
            .unwrap();
            let url = mcp
                .ask(McpLogin {
                    server: name.into(),
                })
                .await
                .expect("login starts");
            assert!(url.starts_with(&format!("{base}/authorize")), "{url}");
            let key = format!("mcp.{name}");
            for _ in 0..200 {
                if grants.version(&key).is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert_eq!(grants.version(&key), Some(1), "the token was stored");
            // The tile gets its "signed in" after the exchange.
            for _ in 0..200 {
                if host.phases.lock().unwrap().len() >= usize::from(in_tile) * 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            ::oauth::set_host(None);
            (host, grants, hits)
        }

        #[tokio::test]
        async fn mcp_login_in_tile_completes_through_the_loopback_and_stores_the_token() {
            let _one = ONE_AT_A_TIME.lock().await;
            let (host, grants, hits) = login("tile-idp", true).await;
            assert_eq!(
                hits.load(Ordering::SeqCst),
                1,
                "the code was exchanged once"
            );
            assert_eq!(
                host.tile_urls.lock().unwrap().len(),
                1,
                "the URL opened in the tile"
            );
            assert!(
                host.system_urls.lock().unwrap().is_empty(),
                "not in the system browser"
            );
            assert_eq!(
                *host.phases.lock().unwrap(),
                vec![::oauth::Phase::Open, ::oauth::Phase::SignedIn]
            );
            let stored = grants.load_json("mcp.tile-idp");
            assert!(stored.contains("mock-access"), "{stored}");
        }

        #[tokio::test]
        async fn mcp_login_with_the_setting_off_opens_the_system_browser_unchanged() {
            let _one = ONE_AT_A_TIME.lock().await;
            let (host, grants, hits) = login("system-idp", false).await;
            assert_eq!(hits.load(Ordering::SeqCst), 1);
            assert!(host.tile_urls.lock().unwrap().is_empty(), "no tile");
            assert_eq!(
                host.system_urls.lock().unwrap().len(),
                1,
                "the system browser got it"
            );
            assert!(
                host.phases.lock().unwrap().is_empty(),
                "no client was told anything"
            );
            assert!(grants.load_json("mcp.system-idp").contains("mock-access"));
        }
    }

    #[tokio::test]
    async fn web_allow_private_network_defaults_true_and_reads_config() {
        let dir = crate::test_dir("mcp-private-cfg");
        let default_rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        assert!(web_allow_private_network(&default_rt));

        let off_rt = Runtime::new(
            figment::Figment::new().merge(("web.allow_private_network", false)),
            dir.path().to_path_buf(),
        );
        assert!(!web_allow_private_network(&off_rt));

        let on_rt = Runtime::new(
            figment::Figment::new().merge(("web.allow_private_network", true)),
            dir.path().to_path_buf(),
        );
        assert!(web_allow_private_network(&on_rt));
    }

    #[test]
    fn entry_parses_per_server_allow_private_network_override() {
        let json = serde_json::json!({
            "mcpServers": {
                "inherit": { "url": "https://observe.privatebase.io/api/default/mcp" },
                "allow": { "url": "https://observe.privatebase.io/api/default/mcp", "allow_private_network": true },
                "deny": { "url": "https://observe.privatebase.io/api/default/mcp", "allow_private_network": false }
            }
        });
        let got: HashMap<String, ServerSpec> = parse_file("priv", &json).into_iter().collect();
        let flag = |name: &str| match &got[name].transport {
            Transport::Http {
                allow_private_network,
                ..
            } => *allow_private_network,
            Transport::Stdio { .. } => panic!("expected http"),
        };
        assert_eq!(flag("inherit"), None);
        assert_eq!(flag("allow"), Some(true));
        assert_eq!(flag("deny"), Some(false));
    }

    #[tokio::test]
    async fn mcp_login_refuses_cloud_metadata_base_urls_even_when_private_allowed() {
        let _grants = secrets::test_grants_read();
        let _secrets = secrets::test_secrets_read();
        let root = crate::test_dir("mcp-login-imds");
        let mcp = actor(root.path(), None);

        for (name, url) in [
            ("imds-v4", "http://169.254.169.254/latest/meta-data/"),
            ("imds-v6", "http://[fd00:ec2::254]/latest/meta-data/"),
            ("imds-host", "http://metadata.google.internal/mcp"),
        ] {
            std::fs::write(
                root.path().join(format!("mcp/{name}.json")),
                serde_json::json!({ "url": url }).to_string(),
            )
            .unwrap();
            let err = mcp
                .ask(McpLogin {
                    server: name.into(),
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("not allowed"),
                "expected cloud metadata refusal for `{url}`, got: {err}"
            );
        }
    }
}
