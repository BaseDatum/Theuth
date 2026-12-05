# Plugins: design, implement, integrate

Status: guide · written 2026-09-11, §3.2–§5 revised 2026-12-05 for per-plugin RPC modules and the wire-event registry · derives from `design/00-architecture.md` §3–4, `design/12-course-correction.md`; where this guide and the code disagree, the code wins. The worked example throughout is `crates/knowledge` (design doc 10, cut into a plugin in 12 §9); read its `src/lib.rs` (≈280 lines) alongside this.

A plugin is a workspace crate that exports one type implementing `runtime::Plugin`. The binary holds a `Vec<Box<dyn Plugin>>` and nothing else. Plugins talk to each other only two ways: **events** on the typed kameo bus (fire-and-forget, zero or more subscribers) and **commands** (`ask` on a named actor found through the kameo registry). There is no shared event enum, no shared config struct, no handle-threading through `main`.

## 1. Should this be a plugin?

00 §1.6: *a subsystem earns a crate only when the current phase needs it.* Decide with this table before writing code:

| You are adding… | It goes… | Why |
|---|---|---|
| A capability the model calls (`grep`, `signal_link`) | a `Tool` in the plugin that owns the state it touches; native fs/shell tools in `tools` | tools are cheap; crates are not |
| A change to how turns run (hints, compaction, cadence) | `agent` | the loop owns the frame (07); a boundary there is costume |
| A pure library with no actors, no config, no events (`models`, `markdown`, `oauth`, `cursor`) | a library crate, listed in 00 §10 as such | nothing to start, nothing to subscribe |
| A subsystem with its own state on disk, its own actor(s), its own tools and/or events, its own config section (`knowledge`, `signal`, `tools`, `rpc`, `tui`) | **a plugin** | this guide |
| Another frontend (Tauri) | a client of the owner RPC; not a plugin | |
| A network peer that authenticates itself with keys and proxies the owner RPC (a phone through a relay) | **a plugin** (`link`, 31) | it owns state (identity, `devices.yaml`), an actor, config and events; the peer's requests are dispatched in-process, see §4 |
| A peer this harness *dials* and exposes to `agent` as a harness source (another theuth on another machine) | **a plugin** (`nodes`, 32) | it owns state (`nodes.yaml`), an actor, config and events; what `agent` needs from it — a `Dialer` per node — arrives as a `RegisterNode` message, never by `agent` depending upward (§3.1) |

Two tests. *Does it need to exist before `main` starts anything else?* — no plugin does; if yours does, it is part of `runtime` or the binary, and that needs a written reason. *Could a user turn it off and still have a working harness?* — a plugin can be left out of the vector or disabled by its config; if the answer is no, it is not a plugin, it is the loop.

## 2. Design first: the doc

Every plugin has a numbered design doc in `docs/design/` **before** the crate exists, and the doc and the code land in the same commit series. 00 is the constitution; when your plugin changes something 00 says, amend 00 in the same commit (12 §0). What the doc must contain, in the shape the existing ones use (01, 05, 09, 10):

1. `Status:` line with date; which docs it extends; where it wins on disagreement.
2. **Decisions that name the alternative they beat.** "We used X because it was needed" is not a decision (00 line 9–10). Library choices: cite the crate and why not the others (00 §1.2: off-the-shelf first; a custom implementation needs a written reason).
3. The **config section** (`foo:` in `config.yaml`) with every key, default, and what `enabled: false` leaves behind.
4. The **commands** (`ask` messages, reply types) and **events** (structs, when published), exactly as the code will declare them — other plugins code against this contract.
5. The **tools** (name, `Risk`, args, what the model gets back), if any.
6. The **UI surface**: slash commands, RPC method names, what the TUI renders.
7. **Data on disk** under `<data_dir>/`: files, formats, what may be deleted and rebuilt.
8. A **runnable check** per implementation step (00 §12 style), and a **Status** section filled in after verification saying what was exercised and what was not (01 §4, 02 §7, 12 header are the pattern).
9. Amendments to 00: add your crate to §10 with "plugin" or "library" and the doc number; if 00 said the thing was "not in v0", add the row to §13's returned-as table.

Not in the doc: a roadmap of later phases for the plugin. Later can write its own doc.

## 3. Anatomy of a plugin crate

```
crates/foo/
  Cargo.toml
  src/lib.rs        // constants, config, actor + messages, events, Plugin impl
  src/<state>.rs    // the thing the actor wraps
  src/tools.rs      // Tool impls + `register()`, if any
```

### 3.1 `Cargo.toml`

```toml
[package]
name = "foo"
version.workspace = true
edition.workspace = true
publish.workspace = true
description = "One line, named by function (00 §1.1)"

[dependencies]
runtime = { workspace = true }
tools = { workspace = true }          # only if you register tools or invoke them
kameo = { workspace = true }
tokio = { workspace = true }
async-trait = { workspace = true }
anyhow = { workspace = true }
serde = { workspace = true }
schemars = { workspace = true }       # wire-visible types
tracing = { workspace = true }
ts-rs = { workspace = true, optional = true }

[features]
ts = ["dep:ts-rs", "runtime/ts", "tools/ts"]   # forward to every crate whose types you embed

[lints]
workspace = true                       # missing_docs = warn, clippy::all = deny
```

Add `foo = { path = "crates/foo" }` to the root `[workspace.dependencies]`; `members = ["crates/*"]` already globs the directory. New third-party crates go in the root `[workspace.dependencies]` with a one-line comment saying which doc chose them.

**Dependency order is acyclic and downward only.** The spine is `runtime ← tools ← knowledge ← agent ← link ← {signal, slack, telegram, nodes, …}`; `rpc-core` (plugin-free RPC contracts) and `wire` (event contracts) sit beside it, `rpc-compose` and `rpc` sit above every plugin they compose, `tui` calls the RPC client above that, and the `theuth` binary depends on everything. Depend on another plugin's crate for its *types* (message structs, events, `Tool` trait) — never to call functions on its state. If you need a crate that depends on you, you have the arrow backwards: the thing you want from it is a message — `link` needing the RPC dispatcher is the worked case: `link` sits below `rpc-compose` and `rpc-compose` sends it a `SetDispatch` message at start (32 §3.1).

A plugin that needs a *handle* only a higher plugin can build (the link plugin dispatches decrypted requests into `rpc`'s `Methods`) receives it as a message from that plugin at start (`rpc_compose::RpcPlugin::start` → `lookup_when::<link::LinkActor>` → `tell(SetDispatch { … })`), never as a constructor argument from `main.rs` (00 §1.4). The higher plugin already depends on the lower one for its types, so the tell is a downward edge that exists anyway.

### 3.2 `lib.rs` skeleton

```rust
//! Foo plugin: one sentence (design doc NN).
//!
//! Public surface consumed by other plugins:
//! - commands on the [`FOO_ACTOR`] actor ([`FooActor`]): [`Ping`], …
//! - events: [`FooChanged`]

use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use runtime::Runtime;
use serde::{Deserialize, Serialize};

/// Registry name of the [`FooActor`].
pub const FOO_ACTOR: &str = "foo";

/// `foo:` config section (NN §x).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FooConfig {
    /// `false`: the plugin starts nothing.
    pub enabled: bool,
}
impl Default for FooConfig { fn default() -> Self { Self { enabled: true } } }

/// Event: something happened (NN §y). Own type; never a variant of another plugin's enum.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]                       // wire shape is { "type": "FooChanged", ... }
pub struct FooChanged { /// … 
    pub id: String }

impl wire::WireEvent for FooChanged {
    const TOPIC: &'static str = "foo.changed";   // owner-qualified, stable; Rust type names never identify topics
}

/// Declare wire contracts before starting producers, including disabled services.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<FooChanged>().await
}

/// The [`FOO_ACTOR`] actor.
#[derive(kameo::Actor)]
pub struct FooActor { state: std::sync::Arc<State> }

/// `ask` → `Result<String, String>`: … (doc comment states the reply type; every message does)
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ping { /// …
    pub text: String }

impl Message<Ping> for FooActor {
    type Reply = Result<String, String>;
    async fn handle(&mut self, m: Ping, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.state.ping(&m.text).await.map_err(|e| format!("{e:#}"))
    }
}

/// The plugin.
pub struct FooPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for FooPlugin {
    fn name(&self) -> &'static str { "foo" }

    // Declare wire-visible events before any producer starts — even when `foo` is disabled (§3.3).
    async fn declare_wire(&mut self, rt: &Runtime) -> anyhow::Result<()> { declare_wire(rt).await }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        // A missing section is Err (figment), not Default — always fall back.
        let cfg: FooConfig = rt.section("foo").unwrap_or_else(|e| {
            tracing::debug!("no [foo] config section, using defaults: {e}");
            FooConfig::default()
        });
        if !cfg.enabled { tracing::info!("foo disabled by config"); return Ok(()); }

        let state = match State::open(&rt.data_dir, rt.clone()).await {   // state publishes via rt.publish
            Ok(s) => s,
            Err(e) => { tracing::warn!("foo unavailable: {e:#}"); return Ok(()); }  // degrade, don't kill startup
        };
        let actor = FooActor::spawn(FooActor { state: state.clone() });
        actor.register(FOO_ACTOR)?;                    // duplicate name → Err; name freed when the actor stops

        // Anything that needs another plugin: wait for it in a task, never block `start`.
        let rt2 = rt.clone();
        tokio::spawn(async move {
            if let Some(reg) = rt2.lookup_when::<tools::ToolRegistry>(tools::REGISTRY_ACTOR).await {
                crate::tools::register(&reg, state).await;
            }
        });
        Ok(())
    }
}
```

Rules encoded above, each of which the tree has been burnt by once:

- **`start` returns fast.** Spawn, register, return. Connecting to things, syncing indexes, waiting on other plugins all happen in spawned tasks (`tools::mcp` is the reference: startup does not wait for one MCP server).
- **Never assume vector order.** Another plugin's actor may not exist yet. Registering something *on* it at start → `rt.lookup_when::<A>(NAME)` in a task (polls until it exists; returns `None` on shutdown, or once every plugin has started and it still does not exist, i.e. the other plugin is disabled). Merely *calling* it → `ActorRef::<A>::lookup(NAME)` at first use, as `ToolRegistry` does for `Approval`. No retry loops of your own, no comments about `main.rs` order.
- **Disabled or broken → `Ok(())` with a log line**, not `Err`. The rest of the harness must come up. Other plugins learn you are absent because the registry lookup fails; make their error text say so (`"knowledge is disabled"`).
- **One `Runtime` clone into anything that publishes.** `rt.publish(event)` is the only way events leave a plugin.
- **Messages are documented as `ask → Reply`.** Handlers that await local I/O may do so on the mailbox; handlers that await another actor or a network **must leave the mailbox** (`ctx.reply_sender()` + `tokio::spawn`, see `ToolRegistry`'s `Invoke`) or a slow peer stalls every caller.

### 3.3 Events

- One struct (or one `#[serde(tag = "type")]` enum per *stream* the UI consumes with one `match`, as `AgentEvent`) per event, owned by the publishing plugin. Never add a variant to another plugin's enum.
- Wire-visible = `Clone + Serialize + Deserialize + schemars::JsonSchema` + `#[serde(tag = "type")]` on structs (without the tag the RPC stream emits an anonymous object; found in 12 §9's smoke test) + `#[schemars(transform = wire::serde_type_tag::<Self>)]` so the published schema carries the tag + `impl wire::WireEvent` (`TOPIC`; optionally `VERSION`, `EXPOSURE`, and `DROP`/`STRIP` for what external plugins may see) + `rt.register_wire_event::<E>()` from the plugin's `declare_wire`. The `wire` crate docs are the contract; topic collisions fail registration. Keep `#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]` where the crate already forwards a `ts` feature.
- Payloads are cloned once per subscriber: deltas carry `Arc<str>`; big non-`Clone` things go as `Arc<T>`.
- Session-scoped events carry `session: SessionId` so `subscribe_events(session)` can filter.
- Subscribing: your actor must use the unbounded mailbox — `Foo::spawn_with_mailbox(args, runtime::subscriber_mailbox())` — then `rt.subscribe::<Foo, T>(&actor).await` per type. Guaranteed + unbounded is the only combination that is ordered, lossless and non-blocking (00 §3); a subscriber that stops draining grows without bound, which is the loud failure we want.

### 3.4 Commands

- One named actor per plugin is the norm (`"tools"`, `"approval"`, `"mcp"`, `"agent"`, `"knowledge"`). Constants `pub const FOO_ACTOR: &str`.
- Message structs live next to the actor that answers them and are `pub`; frontends import them from your crate. Serde-derive them: RPC hands them JSON.
- Reply types that are your own structs need `kameo::Reply` (derive) — see `knowledge::types`. `Result<T, String>` is the convention for fallible asks; the `String` is what the user sees.
- A hot path that would otherwise `ask` many times per turn may hand out a handle once (`knowledge::Handle` → `Arc<Knowledge>`); document that it exists and why.

### 3.5 Tools

```rust
pub struct PingTool(Arc<State>);

#[async_trait::async_trait]
impl tools::Tool for PingTool {
    const NAME: &'static str = "foo_ping";
    const RISK: tools::Risk = tools::Risk::ReadOnly;   // ReadOnly | Mutating | Destructive — the ONLY permission input
    type Args = PingArgs;                              // #[derive(Deserialize, JsonSchema)]; field docs become the schema
    fn description(&self) -> String { "…".into() }    // pure function of config: no clock, session, roster (07 §2.2.5)
    async fn call(&self, args: PingArgs, cx: tools::ToolCx) -> anyhow::Result<tools::ToolOutput> {
        Ok(tools::ToolOutput::ok(text))                // errors the model should see: ToolOutput::err(..), not Err
    }
}

pub async fn register(reg: &ActorRef<tools::ToolRegistry>, s: Arc<State>) {
    let _ = reg.ask(tools::RegisterTool(Arc::new(PingTool(s)))).await;
}
```

- `Risk` is the whole permission contract (00 §4, 12 §5): `tools.policy` maps it to allow/ask/deny; the two UI switches only rewrite ask→allow. Do not add a gate, a flag, or a per-tool policy. Choose `Risk` by what the tool can do to the world, not by how much you trust it — `knowledge_put` is `ReadOnly` because it only writes inside the harness's own, versioned, restorable bundle (10 §6 argues this; argue yours in your doc).
- Names are global and unprefixed; a clash with a native tool loses (logged). Pick `foo_verb`.
- Fill `ToolOutput::structured` and set `RETURNS` when the Python runtime should get a value, not text (08 §3.2).
- Everything that can affect the world goes through `Invoke`. If your plugin lets the model do something without a tool call, that is a bug (00 §4).
- `CONSUMES_SECRETS` (default `true`) stays `true` unless your tool's arguments are an inert artifact the harness stores rather than acts on. `app` is the one `false`: a `{{secret:…}}` in app source is data, committed literally and expanded only by the Query/Mutation call that later consumes it (46 §6, 00 §4). Setting it `false` on a tool that talks to anything would skip the secret `Ask` and the expansion; do not.
- A tool call the *user* triggers from a UI, not the model, still goes through the registry — `tools::AppInvoke` with a `UserActivation` — never around it. It is the only second entry beside `Invoke`; a new plugin should not need a third (46 §6.1).

#### 3.5.1 Prompt block (optional)

If the model needs to know *when* to reach for your tools — not their signatures, the schemas carry those — register one paragraph next to them:

```rust
let _ = reg.ask(tools::RegisterPrompt { plugin: "foo", text: FOO_PROMPT.to_owned() }).await;
```

- It lands in the system prompt at the next turn start, sorted with the other plugins' blocks, before the agent's own guidance (07 §4 part 7). The harness owns headings and order; write plain sentences.
- Pure function of config: no clock, session, roster, counts. Anything that varies per turn busts the system cache for every session (07 §2.2.5). Knowledge's block is one `const` (`knowledge::tools::PROMPT`).
- One paragraph. If you need more, the model needs a skill (`~/.theuth/skills/`), not a longer prompt.
- `tools::UnregisterPrompt("foo")` when your plugin turns itself off at runtime; a plugin that never starts never registers, so `foo.enabled: false` removes the text with no extra code.
- `/prompt` in the TUI shows the rendered result; that is the check.

### 3.6 Config

- `rt.section::<FooConfig>("foo")` — one section per plugin, `#[serde(default)]`, missing section → `Err` → fall back to `Default`. Never read another plugin's section; if you need a value it owns, that is a message.
- Env overlay is automatic: `THEUTH_FOO__ENABLED=false`.
- Writing back: `runtime::write_config_value(&rt.data_dir.join("config.yaml"), "foo", "key", "value")` rewrites one line and keeps comments (02 §2 explains why not a serde round-trip).
- Add your section, commented, to `DEFAULT_CONFIG` in `crates/theuth/src/main.rs` (first-run template) and a bullet to README's config list.
- State on disk lives under `rt.data_dir` (`~/.theuth/`); say in the doc which files are truth and which are derived and deletable.

## 4. Integrate

Order of edits once the crate compiles on its own.

1. **`crates/theuth/src/main.rs`** — one line in the plugin vector: `Box::new(foo::FooPlugin)`. Position is convention only (tools first, frontends last); nothing may depend on it. `theuth/Cargo.toml` gains the dep.
2. **Commands (RPC)** — each plugin owns its wire methods; there is no central command list. In your crate declare a jsonrpsee trait annotated `#[rpc_core_macros::rpc_descriptors(owner = "foo", descriptors = rpc_descriptors, audience = "owner")]` and `#[rpc(server, client)]` (`#[method(name = "foo_ping")]`; see `agent::rpc_skills::SkillsApi`), implement its `…Server` on `rpc_core::Server` as lookup + one `ask` (a small `rpc_support.rs` with a `lookup::<FooActor>(FOO_ACTOR)` helper that maps `NOT_RUNNING` to "foo is disabled", as `knowledge::rpc_support` does), and expose `pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule` (`knowledge::rpc_module` merges its sub-modules with `rpc_core::merge_described`). Then add `foo::rpc_module(server.clone())` to the list in `rpc_composition` in `crates/theuth/src/main.rs`. Only methods that need several plugins at once live in `crates/rpc-compose` (`api.rs`, `CompositionApi`). The TUI calls the methods in-process, the desktop over the socket; both use generated clients of the same trait. Events need no bridge code: declaring the `WireEvent` (§3.3) is what puts them on `subscribe_events` / `subscribe_topics`, and the discovery catalog is generated from the declarations. After a contract change run `just wire-schema` and, once you have reviewed the diff, `just wire-schema-accept`; `just ts` / `just ts-desktop` regenerate the TypeScript bindings. A new event *variant* that clients mirror additionally needs a `republish!` line in `rpc-compose/src/client_mirror.rs`.

   A plugin that serves RPC on a socket it owns does not add a second server: it asks `rpc_compose::methods(rt, module)` with the composition root's `rpc_core::ModuleFactory` for the `jsonrpsee::Methods` once and dispatches each request text with `Methods::raw_json_request` (the `link` plugin, 31 §6.2; `crates/link/src/conn.rs`). A method whose effect must be scoped to *the connection that called it* (an open app view, a request the client may retry) is declared `with_extensions` and reads the `rpc_core::RpcPeer` the listener put into the request; no peer → `-32002`, never "treat as local" (`get_app` needs none, `app_call_tool`/`app_call_status`/`app_close` do; 46 §6.3).
3. **TUI** (`crates/tui`) — a panel or slash command is a typed component in `crates/tui/src/components/<foo>.rs` (a `Declaration { id, interests, slash, bindings }` plus its request/reply messages; `skills_prompt.rs` is a small example), added to the `mod` block in `components/mod.rs` and registered in `compose` in `components/registry.rs`. It calls the generated RPC client and lists the wire topics it follows in `interests`. Menus are modal like the approval box; approvals take precedence (02 §4).
4. **Signal / Slack / Telegram** (`crates/signal`, `crates/slack`, `crates/telegram`) — only if a chat channel needs it; slash commands there mirror the TUI.
5. **Docs** — your design doc's Status section; 00 §10 line; README crate list and the `TUI:` paragraph; `docs/design/02` if you add a menu.

There is no hand-maintained central command list, but there is one pattern: a lookup + one `ask` inside your own crate's `rpc_module`. If you find yourself writing a second server or a shortcut around it, stop.

## 5. Verify

Every step of the plan ends with a runnable check, not a test suite (00 §12). Minimum before the doc's Status section is written:

```sh
cargo check --workspace --all-targets      # 0 warnings (missing_docs)
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
just wire-schema                           # regenerate the production OpenRPC + wire catalog; review the diff
```

Then the real binary, headless, on a scratch data dir:

```sh
THEUTH_RPC__LISTEN=127.0.0.1:7791 ./target/debug/t --headless --data-dir /tmp/theuth-x   # --data-dir also reads THEUTH_DATA_DIR
# token: /tmp/theuth-x/token ; ws://127.0.0.1:7791/?token=<token> ; JSON-RPC 2.0
# list_tools → your tools present with the right risk; your methods round-trip;
# subscribe_events → your events arrive with "type"; set foo.enabled=false, restart → tools gone, methods say disabled.
```

The TUI on a real pty (`pyte`, as 02 §7 did) when you added a menu. Write down what you did **and what you did not exercise** — that line is the most useful thing in every Status section we have.

Tests are for logic a plausible bug would break (parsers, ranking, file-format round trips: `knowledge::store`, `harvest::parse_harvest`), in the crate, `#[cfg(test)]`. Not for wiring.

## 6. Checklist

Design
- [ ] `docs/design/NN-foo.md`: decisions with alternatives, config, commands, events, tools, UI, disk, checks
- [ ] 00 §10 line (plugin/library, doc NN); 00 §13 row if the subsystem was "not in v0"; any 00 sentence your design contradicts is amended in the same commit

Crate
- [ ] `crates/foo`, root `[workspace.dependencies]` entry, `[lints] workspace = true`, `ts` feature forwarding
- [ ] `FOO_ACTOR`, `FooConfig` (`#[serde(default)]`, fallback on missing section), events with `#[serde(tag = "type")]` + `WireEvent` + `declare_wire`, messages documented as `ask → Reply`
- [ ] `start`: reads config → disabled/broken returns `Ok(())` with a log → spawns + `register(FOO_ACTOR)` → cross-plugin registration via `lookup_when` in a task → returns
- [ ] Tools: `Risk` argued in the doc; description a pure function of config; `register()` after `lookup_when::<ToolRegistry>`
- [ ] Nothing reads another plugin's config section or calls into its state directly

Integrate
- [ ] `main.rs` vector line; `DEFAULT_CONFIG` section; README config bullet + crate list
- [ ] RPC trait + `rpc_support` + `rpc_module` added to `rpc_composition` in `main.rs`; `just wire-schema-accept` after review; TUI component registered in `components/registry.rs`

Verify
- [ ] check / clippy `-D warnings` / test / `just wire-schema` green
- [ ] headless smoke over RPC incl. `enabled: false`; pty for menus
- [ ] Status section in the doc: exercised, not exercised

## 7. Worked example and counter-examples

**`knowledge`** (10, 12 §9). State: `store.rs` (OKF files + FTS5), `repo.rs` (gix). Actor: `KnowledgeActor` as `"knowledge"`, nine messages incl. a `Handle` for the loop's hot path. Event: `KnowledgeChanged`. Tools: seven `knowledge_*`, registered after `lookup_when::<ToolRegistry>`. Config: `knowledge: { enabled }`; the *loop's* use of it (hint cadence, harvest cadence) stayed in `agent.knowledge` because that is agent policy. The harvest **model call** stayed in the agent because only the loop has the frame — the plugin boundary went where the data already crossed an `Arc<Knowledge>` method, not where it would have forced the frame across the bus. That is the general rule for cutting a plugin out of `agent`: move the state and its tools, leave the frame.

**`signal`** (09): a frontend plugin. Subscribes to `AgentEvent`/`ApprovalRequested`, sends `SendInput`/`Resolve` by ask, owns its own `SignalEvent`, registers two tools, and owns the `--link-signal` pairing flow inside `start` (`LinkOpts`) — the binary knows only the plugin type.

**`computer`** (27): the plugin whose tools hold `Arc<Ctx>` directly (screen capture and the enigo input thread need no actor turn) and whose `Computer` actor exists only so RPC has a lookup target for `computer_permissions`.

**`app`** (46): the plugin with embedded JavaScript. Its validator is the upstream TypeScript parser, bundled and run in-process in a bare deno_core isolate on its own lazily started thread (crate `js-runtime`), with a second isolate on its own thread for parse-only mermaid fence checks; each has a queue of 8 and a deadline (2 s for OpenUI, 5 s for mermaid), and a timeout, heap-limit hit or crash rebuilds that isolate and fails that one request (`app::helper`). That is allowed because the boundary is cold — one final document per publish, diagnostics back, no render tree, no callback into tools — and because the alternative was a second grammar. It is not a precedent for a JS plugin runtime. Everything else is ordinary: one `Apps` actor as `"app"`, RPC methods that are lookup+ask, one own event `AppCallChanged`, `app: { enabled }` (disabled registers nothing, existing artifacts stay readable), typed `artifact::Commit`/`ListInvocations` commands instead of writing the artifact DB, and `tools::AppInvoke` instead of a private gate.

**`document`** (59): the plugin with a headless editor. It owns every BlockNote document in theuth — knowledge concepts, notes, markdown artifacts, meeting notes — as one `yrs::Doc` per document under `<data_dir>/documents/<id>/` (`meta.json`, `snapshot.yjs`, an append-only `updates.log` tagged per author — owner, agent session, file, member static — `snapshots/<ts>-<label>.yjs`; `index.sqlite` for lists; `.trash/` swept after 30 days) and is the *authority*: clients send Yjs updates, it applies, logs, fans out to the document's other subscribers (`DocEvent::Update{by}`), and re-exports the derived markdown file (`knowledge/<id>.md`, `documents/<id>/note.md`, the artifact blob, the meeting's `summary.md`) 400 ms after the last change; a foreign edit of that file (the `notify` watcher, `knowledge` hooks) comes back as a block-diff import stamped `File`. Markdown ↔ blocks and the §5 block edits go through the documents helper (`packages/documents`, BlockNote's `ServerBlockNoteEditor` on linkedom, bundled to one script embedded in `t`), run in-process by `js-runtime` in a deno_core runtime on its own `documents-js` thread: the same JSON request lines with `{"ev":"update"}` pushes, a deadline, a heap cap and panic containment per request, the runtime rebuilt after a fatal failure and the mirrors reopened (`document::helper`). One actor, `"document"` (`DocumentActor`, `DOCUMENT_ACTOR`), messages `OpenDoc`, `ApplyUpdate`, `Subscribe`, `AwarenessUpdateMsg`, `Lookup`/`Ensure` (binding → document, created on demand), `ImportMarkdown`, `Edit`, `Outline`, `Markdown`, `CreateNote`/`Create`, `Rename`, `DeleteNote`/`Delete`, `ListDocs`, `Snapshot`/`Snapshots`/`Restore`, `SetDerived`, `UndoLastAgentEdit`, `Tick`, and the sharing set `LinkCreate`/`LinkRevoke`/`Join`/`MembersOf`/`MemberSet`/`MemberRevoke`/`SetName`; other plugins hold `document::Handle`. Events `Exported` (the file is on disk; `knowledge` indexes and commits) and `DocumentChanged` (lists). Six tools, `doc_read` (ReadOnly) and `doc_insert/replace/delete/move/create` (Mutating), each writer one helper `edit` → one transaction stamped `Principal::Agent{session}` and announced by `Authored` so the editors reveal it; blocks a share-link member last wrote are labelled `by <name> · doc-member:<pub8>` in `doc_read` and the prompt block calls them untrusted input (59 §11). RPC: `doc_list/resolve/open/update/awareness/subscribe/snapshots/restore/undo_agent/create/rename/delete`, owner-only `doc_members/member_set/member_revoke/link_create/link_revoke`, guest-reachable `doc_join/set_name` (mode-2 conns are gated to the `doc_*` member subset in `link`). Config `documents: { enabled, export_debounce_ms, max_doc_bytes, snapshots_keep, agent_color, max_members, sharing, idle_unload_secs, max_open_docs }`; the guest handshake rate is `link.guest_handshakes_per_minute` because the handshake is the link crate's. Limits (59 §4.7, §11): 8 MiB per document, 48 KiB per client update, 64 members, 4 awareness states/s per connection, 256 loaded documents, unload after 10 min idle with the log compacted into `snapshot.yjs`. What stayed out: the editor UI (`crates/desktop/ui/src/components/editor`, `lib/doc/provider.ts` — the Yjs provider over the RPC with an IndexedDB offline FIFO on link devices) and the owners' policy (`knowledge`, `artifact`, `meeting` decide *when* to import, snapshot and rename; `document` only knows how).

**Not plugins, deliberately**: `models` (a data file and a resolver), `markdown` (a renderer), `oauth` (PKCE + token store), `cursor` (a protocol client behind `agent::backend`). No actors, no config sections, no events. Listed in 00 §10 as libraries. If one of them grows an actor, it becomes a plugin and gets a doc.
