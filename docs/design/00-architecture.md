# Architecture: event bus + plugins

Status: draft v0 · 2026-09-11 (v0 text 2026-09-09; additions past v0 scope are
marked "added in NN")

A single-process Rust harness that does things for the user. Plugins are
in-process crates that talk to each other only through a typed message bus.
Any frontend (terminal, desktop app, editors over ACP) attaches over JSON-RPC.

Decisions below are final unless a spike in §9 falsifies them. Every decision
names the alternative it beat and why.

## 1. Non-negotiables

1. **No branding.** Crates, modules, types, config keys are named by function.
   The only product name is the binary `theuth`.
2. **No reinvented wheels.** Off-the-shelf library first; we write glue. A
   custom implementation needs a written reason in this doc.
3. **Patch dependencies when needed, don't wait on upstream.** Patches live
   in-repo via `[patch.crates-io]` with the diff and reason recorded; drop
   them when upstream catches up.
4. **No god-wiring.** The binary owns the plugin vector and the explicit RPC
   module merge list, not subsystem behavior or threaded actor handles.
   Plugins register themselves on the bus. (jarvis: `jarvisd` imported every
   subsystem and threaded handles between them.)
5. **No central event enum, no protocol dumping ground.** Each plugin owns its
   message types. The shared crate holds only the plugin trait and the handful
   of cross-plugin contract types listed in §4, with a hard size ceiling.
   (jarvis: `types.rs` 129 KB, `rpc.rs` 197 KB, one `Event` enum.)
6. **A subsystem earns a crate only when the current phase needs it.**
7. **Permissions are one contract type from day one**, not a subsystem that
   accretes. (jarvis: tiers, approvals, kill switch, safe mode grew ad hoc.)
8. **Not a coding agent.** The tool set is what an assistant needs to act on
   the user's machine: shell, files (read, write, list, `grep`, `edit`),
   MCP, python, and whatever plugins register. We do not ship coding-specific
   natives (LSP, notebooks, git clients, diff review, refactoring): those are
   a use of the harness, not a product line (12 §10). Searching, editing and
   *understanding* files — `grep`, `edit`, and the `codeindex`
   symbol/reference index (60) — are assistant work, not coding-agent work;
   the line is drawn at tools that need a language toolchain or perform edits
   by symbol. oh-my-pi
   is inspiration for loop shape, tool ergonomics, sessions, steering,
   subagents, skills — not for its tool set. Providers may be whoever mints
   the token; a provider-required identity line (05 §2.3) is not product
   branding and is not shown for key auth.

Knowledge history inspection (10 §8, 25 §8) stays inside the `knowledge`
plugin: `gix` compares a selected commit with its parent and RPC serves the
concept diffs to both frontends. This is visibility into the harness's own
memory, not a general git client. Rejected: frontend git commands or a second
history database; neither works consistently on phones, and the existing
bundle already owns the record.

Human search (26, 49) follows the same rule: each owner searches its own
store — `agent` sessions, `artifact` records and saved bytes, `knowledge`
current concepts and their gix history — behind owner commands, and
`rpc_compose::search::run` only asks the selected owners and returns their pages in
fixed order. The `search` RPC and the registered `search` tool are two
adapters over that one function. Query policy, snippets and highlight
ranges live in the pure `search` library; no search plugin, search database,
or history index exists, and caches are owner-local and disposable (49 §4).

## 2. Process model

One process. `theuth` runs the bus, the agent, the tools, and the terminal UI
in-process. The RPC server is a plugin; enabling it turns the same binary into
a headless daemon that a Tauri app or a second terminal attaches to.

Rejected: daemon + thin clients from day one (jarvis). Forces every UI
interaction through serialization before there is a second UI.

**How a GUI starts the daemon.** A Tauri `.app` launched from Finder has
launchd's environment, not the shell's. It opens a pty and runs
`$SHELL -l -i -c 'exec t --headless'` on it - a terminal for one command,
no window - so the daemon is exactly the process a terminal would have
produced. Design doc 18; the bundle around it (sidecar, signing, tray) is
25 §5. **How a server starts it.** `t --install-service` writes a launchd
LaunchAgent or a systemd user unit whose command is the same
`$SHELL -l -i -c 'exec t --headless'` without the pty (the journal /
`logs/service.log` is the transcript), starts it, and pairs the box to the
user's main harness as a node; 32 §5.1. How any of them stays current: 39
(added in 39, 2026-09-17).

**Apps helper subprocess (46, added 2026-09-18):** the one exception to
"everything in-process". Final OpenUI validation runs in `theuth-app-parser-<hash>`,
a Bun-compiled copy of the same pinned upstream TypeScript parser the desktop
renders with, shipped beside `theuth` and spawned lazily by `crates/app` on the
first `app` call (`--version` must print this binary's library hash first;
JSON lines over stdio, 8 queued requests, 2 s deadline, killed and replaced on
timeout or crash). It sees a final source and a tool snapshot and returns
diagnostics and metadata — never a render tree, never a tool call. Rationale:
one maintained grammar instead of a Rust reimplementation, and the boundary is
cold (one document per publish; per-token parsing stays in the client's JS
heap). No custom Rust grammar, no Monty app backend, no generic JS plugin
runtime. `t --app-parser-hash` lets packaging and the updater (39) check the
helper against the binary.

**2026-11-21 (apps in-process, phase 1):** the exception above no longer holds
for OpenUI check/merge. The same TypeScript runs as a committed bundle in a bare
deno_core isolate inside `t` (crate `js-runtime`, its own lazily started thread,
watchdog deadline, heap cap, panic containment, rebuild on failure); no child
process, no `--version` handshake. Mermaid fence checks fail open until their
own in-process phase. `theuth-app-parser-<hash>` survives only as a tiny
compatibility stub in release payloads for installed updaters; `t
--app-parser-hash` stays. See `apps-inproc-as-built-P1.md`.

**2026-11-21 (apps in-process, phase 2):** mermaid fence checks run in-process
too, in their own deno_core isolate and thread (no jsdom, no child); nothing
of the Bun helper runs any more. See `apps-inproc-as-built-P1.md` § Phase 2.

## 3. Message bus: kameo

Library: `kameo` 0.22 + `kameo_actors` 0.8 (`MessageBus`, `PubSub`, `Broker`).

Why kameo over the field:
- **Typed request/response and pub/sub in one primitive.** `ActorRef::ask`
  gives correlated typed replies; `kameo_actors::MessageBus` routes by Rust
  type (`Register(actor.recipient::<T>())`, `Publish(T)`). This is exactly
  "one Rust type per event, subscribe by type" without writing a bus.
- **Bounded mailboxes + explicit `DeliveryStrategy`** (`Guaranteed`,
  `BestEffort`, `TimedDelivery`, `Spawned`, `SpawnedWithTimeout`). jarvis's
  `tokio::broadcast` silently dropped on lag; here the policy is chosen per
  publish site and lag is observable.
- **Supervision and panic isolation** for free: a plugin actor panicking does
  not take down the loop.
- Optional `remote` (libp2p) feature exists; we do not enable it. Frontends
  use JSON-RPC (§7), not remote actors.

Rejected:
- `ractor` 0.16: mature (Meta), but messages are one enum per actor, so
  type-routed pub/sub (`pg`) needs a shared enum or downcasting — the thing
  we are avoiding.
- `actix` 0.13: system-runtime coupling, dated async story.
- `tokio::sync::broadcast` per type in a `HashMap<TypeId, _>`: is a custom bus.
- `messagebus`, `busrt`, `postage`: low maintenance or wrong shape.

Vocabulary (kameo terms, no wrappers):
- **Event**: a `Clone + Send + 'static` struct published via `MessageBus`.
  Zero or more subscribers. Fire-and-forget.
- **Command**: `actor_ref.ask(Msg)` to a specific actor. Exactly one handler,
  typed reply. Actors are found through the kameo registry by name:
  `actor_ref.register("tools")?` / `ActorRef::<Tools>::lookup("tools")?`.
  Sync, process-global, typed (wrong type → `BadActorType`), duplicate name →
  error, name freed on actor stop. Never enable kameo's `remote` feature: it
  replaces this API with an async libp2p one (features unify across the graph).
- **Wire-visible** types additionally derive `serde::{Serialize, Deserialize}`
  and `schemars::JsonSchema`. Only these cross the RPC boundary.

Delivery: `Guaranteed` on the one shared `MessageBus`, and every subscriber
actor uses an **unbounded mailbox** (`spawn_with_mailbox(.., mailbox::unbounded())`).
Spike 2 showed why the obvious alternatives fail: `Guaranteed` with bounded
subscribers head-of-line-blocks the whole bus on the slowest subscriber;
`BestEffort` drops silently with no signal to anyone; `Spawned` never blocks
but gives no ordering across messages to the same subscriber (garbles
`TextDelta` streams). Unbounded + Guaranteed = ordered, lossless, non-blocking;
the ceiling is memory on a subscriber that stops draining, which is a bug we
want loud, not hidden. Payloads are cloned once per subscriber, so deltas
carry `Arc<str>`; non-`Clone` payloads are published as `Arc<T>`.

## 4. Plugin system

A plugin is a workspace crate exporting one type that implements the trait
below. How to design, build and wire one: `../plugins.md`.

```rust
// crate: runtime
pub trait Plugin: Send {
    fn name(&self) -> &'static str;
    /// Declare contracts without starting actors, opening stores or listeners.
    async fn declare_wire(&mut self, rt: &Runtime) -> anyhow::Result<()> { Ok(()) }
    /// Spawn actors, register recipients on the bus, register named actors.
    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()>;
}

pub struct Runtime {
    pub bus: ActorRef<MessageBus>,   // kameo_actors, Guaranteed
    pub config: figment::Figment,    // §9; plugins call rt.section("name")
    pub data_dir: PathBuf,
    pub shutdown: CancellationToken, // any plugin may end the process
    // Private typed extension storage omitted; accessed through rt.extension(init).
}
// helpers: rt.publish(event), rt.subscribe::<A, T>(&actor), subscriber_mailbox()
```

`crates/theuth/src/main.rs` builds `Runtime` and the selected plugin vector.
Its `declare_plugins` visits those same objects, captures their names, awaits
each declaration hook, freezes the wire registry, composes the RPC modules
and freezes discovery before `start_plugins` runs any start hook.
Plugin order is the vector order; a plugin needing another looks it up by name
at first use. A plugin may wait for a named actor at start
(`Runtime::lookup_when`, 12 §2); it must not assume vector order. A plugin
may consult another plugin's classifier through the registry (`decision`'s
`Ask → Decision`, 57 §2), but a `Tool` must not hide a paid model call behind
that — the oracle is local and its cost is latency only.

Shared crate `runtime` owns plugin/runtime contracts and shared identities,
not plugin message catalogs. The tool and approval contracts live in `tools`;
the agent's commands and `AgentEvent` live in `agent`. Its private typed
extension storage, reached through `Runtime::extension`, lets an infrastructure
owner share state across Runtime clones without adding its types to runtime.
The original hard 400-line ceiling remains the shared crate's budget; wire
contracts live outside it rather than relaxing that rule.

The wire layer has separate, enforced boundaries:

| Crate | Owns | Workspace dependencies at the infrastructure boundary |
|---|---|---|
| `wire` | Owner-declared event contracts, registry and generic fanout | `runtime` only |
| `rpc-core` | Shared server state, identity, actor/error helpers, generic stream backlog, descriptors, discovery and compatibility machinery | `runtime`, `wire`, `rpc-core-macros` |
| `rpc-core-macros` | The owner-trait descriptor attribute | No normal workspace dependencies; `rpc-core` is dev-only |
| `rpc` | Generic WebSocket accept/authentication, engine discovery/locking, local/remote clients, diagnostics and infrastructure methods | `rpc-core`, `runtime` only |
| `rpc-compose` | Irreducible cross-plugin methods and application adapters | May depend on infrastructure and plugin owners; never a dependency of either `rpc` or `rpc-core` |
| `theuth` | Selected plugin declarations and the sole production/export all-owner RPC list | Composition root |

`crates/rpc/tests/dependency_limit.rs::workspace_dependencies_only_shrink`
enforces exactly `rpc-core` + `runtime`, with no workspace dev dependencies.
It checks normal/build/dev sections on every target, resolves package aliases
and path dependencies, includes optional dependencies, and rejects stale
allowances as well as new ones. Matching ratchets in `crates/rpc-core/tests/`,
`crates/rpc-core-macros/tests/` and `crates/tui/tests/dependency_limit.rs`
keep their own allowed sets honest; external library dependencies are not
workspace-plugin dependencies.

Every owner implements its generated server trait on `rpc_core::Server`.
Clones share all six handles: runtime, event feed, private membership, focus,
seen alerts and follow leases. Fresh servers use the Runtime's one
`Arc<wire::WireFrame>` feed and process-wide insert-only private membership;
focus, seen and follow maps are fresh per server and shared by its clones.
Core contains no plugin registration, domain RPC traits, sessions registry
calls or artifact operations.

`rpc_compose::prepare` installs the immutable forwarding hooks and per-runtime
insight hooks; main calls it before merging. `agent::rpc_forward` owns
forwarding; its five hooks read current session/artifact registries on each
call, never a runtime captured at first installation. Authorization belongs to
`agent::rpc_support::RpcServerExt`, not inherent `Server` methods.
`decision::rpc_support::RpcDecisionExt` and
`sessionsync::rpc_support::RpcSessionMoveExt` expose owner operations without
cross-domain calls through generated wire traits.

RPC methods live with the lowest acyclic owner, not necessarily the event's
owner: agent jobs/skills/turns use `agent::rpc_jobs`, `agent::rpc_skills` and
`agent::rpc_turns`; meeting/calendar/brief methods live in `meeting`, speech
and dictation in `talk`, network in `nodes`, routines in `schedule`,
credentials in `secrets`, boards in `roster`, kernels in `cells`, MCP in
`mcp-server`, sandboxes in `sandbox`, screens in `computer`, and codemap in
`codeindex`. Previously mixed domains split across owners: document/notebook
operations span `document` and `agent`, artifacts/apps span `artifact`, `app`
and `agent`, and messaging spans `agent`, `a2a` and the channel owners.
Shared helpers remain in owner `rpc_support` modules; `tasks::rpc_support`
owns the shared tasks lookup. `rpc_compose::api::clients` collects the
canonical generated owner client traits for consumers.

Events: a plugin may publish one struct per event or one `#[serde(tag =
"type")]` enum per event *stream* — `agent::AgentEvent` is the latter because
every UI consumes the whole stream with one subscription and one `match`.
Both are the owning plugin's types; the rule being enforced is "no shared
enum edited by every plugin", not "no enums".

### Tool contract (oh-my-pi ergonomics)

```rust
pub trait Tool: Send + Sync + 'static {
    const NAME: &'static str;
    const RISK: Risk;                      // ReadOnly | Mutating | Destructive
    type Args: DeserializeOwned + JsonSchema + Send;
    fn description(&self) -> String;
    async fn call(&self, args: Self::Args, cx: ToolCx) -> anyhow::Result<ToolOutput>;
}
```

No `summary()`: `ToolCallStarted`, `HistoryEntry::Tool` and
`ApprovalRequested` carry the raw `args: serde_json::Value` and every UI
formats them itself (`tui::model::describe`: `shell` → the command with a
`$ ` prompt, anything else → `key: value` per argument, long strings
collapsed to their size). One presentation function, no per-tool string in
the agent, structured args for any frontend.

`schemars` produces the JSON Schema that `genai::chat::Tool` needs; no
hand-written schemas. A `ToolRegistry` actor (in `tools`) holds
`HashMap<String, Box<dyn ErasedTool>>` and answers `ask(ListTools)` /
`ask(Invoke)`. MCP servers add tools to the same registry (§6).

`tools::secrets` is the one hook between the gate and `tool.call`:
placeholder expansion in, value scrubbing out (37 §3.4). No other
middleware exists; a second one amends this sentence first.

`ToolOutput.files` is the model's view, not the user's (17 §10; 35 §13,
added 2026-09-16): a tool may return the page-1 PNG of a document it
rendered so a vision model sees what it made; the artifact itself is
announced to frontends by the owning plugin's own event (`ArtifactShown`),
never by `files`.

A plugin that wants the model to know *when* to use what it registered
sends `ask(RegisterPrompt { plugin, text })` to the same registry (added
2026-09-11): one static paragraph, a pure function of config. The agent
fetches `ask(ListPrompts)` at turn start next to `ListTools` and renders the
blocks, sorted by plugin name, as one baseline part (07 §4 part 7). The
agent's own `GUIDANCE` const keeps only what the agent owns (todo,
subagents); no plugin's usage text lives in `agent`. Alternatives rejected:
(a) `Plugin::prompt()` on the trait — `start(self: Box<Self>)` consumes the
plugin before the agent runs, so `main.rs` would carry the texts between
plugins (§1.4), and the text could not depend on the plugin's config; (b)
plugins appending to `<data_dir>/prompt.md` — the user's file, and the text
outlives a disabled plugin; (c) tool descriptions alone — cross-tool
guidance ("check hints *before* assuming") has no tool to hang on.

Loop-local exception: `todo` and `python` are dispatched by the turn, not
the registry (07 §5, 08). `todo` is turn state, not a capability. Every host
call `python` makes is `Invoke` and takes the gate. A third loop-local name
amends this sentence first. Test: if it can affect the world without
`Invoke`, it is a bug.

### Permission gate

One contract: `Risk → PolicyAction` from `tools.policy` (`{ read_only =
"allow", mutating = "ask", destructive = "ask" }`). A call whose arguments
carry a `{{secret:…}}` placeholder resolves to at least `Ask` before the
two switches apply (37 §0.4); 28 folds this into `consequential`. On `Ask`
the registry publishes `ApprovalRequested` (Guaranteed) and awaits
`ask(Resolve { id, decision })` from whichever UI answers first; timeout →
deny. Two UI
switches rewrite `Ask` to `Allow` and nothing else: the persisted
`tools.approvals: false` (written back to `config.yaml` by `SetApprovals {
session: None }`) and the in-memory per-session set (`SetApprovals {
session: Some(id) }`, inherited by subagents through `SetParent`). `Deny` is
never rewritten. MCP config assigns a tool's `Risk` or hides it; it is not
a second policy (12 §5; MCP risk comes from the server's tool annotations).

**Explicit-action approval (46, added 2026-09-18):** `tools::AppInvoke` is
the registry's second entry beside `Invoke`. It carries an optional
`UserActivation { record_call_id, action_id, request_id }` that the `app`
actor constructs only for a `press` trigger after checking the committed
binding; the registry re-checks visibility, the pinned tool identity and the
arguments against the current schema, then resolves policy as usual. `Deny`
is final. `Ask` with a matching activation dispatches with no
`ApprovalRequested` — the press was the approval, including destructive and
`{{secret:…}}`-bearing calls. `Ask` without activation (a timer or state
refetch) returns `NeedsApproval` and runs nothing; the client shows a
Load/Refresh affordance whose press is the approval. Model calls through
`Invoke` are untouched and never inherit a press; the session switches are not
changed. `Tool::CONSUMES_SECRETS` (default `true`) is the other addition: `app`
sets it `false` because its arguments are an inert artifact, so a placeholder
in app source neither raises the publish to `Ask` nor is expanded there; it
expands only inside the terminal Query/Mutation tool call that consumes it.

**Availability is not approval (50 §0.5, §2; implemented 2026-09-18,
verification pending):** `agent.communication` (default off; a persisted
global ceiling, `/communication on|off always`) and an in-memory per-session
opt-out inherited through *stored* ancestry (`/communication on|off`) decide
whether `discover_peers`, `send_message` and `spawn_subagent` exist for a
session at all: absent from the tool snapshot, refused at admission, and
re-checked once an approval resolves (`tools::communication`, an agent-owned
`CommunicationAccess` the registry consults). Same precedence as the two
approval switches — global-off beats a session `on`, an ancestor's opt-out
beats a descendant's `on` — but it is a capability switch, not a second
allow/ask/deny policy: it can only remove a route, never grant permission.
`Risk → PolicyAction` still runs for every call it lets through
(`send_message` is `Mutating`: default policy asks); `/approvals off` does
not turn communication on, `/communication on` skips no prompt, and `Deny`
still wins.

TUI: `/approvals [on|off] [always]`; RPC: `set_approvals`; header shows
`approvals off` while either switch is off.

## 5. Agent plugin

Library: `genai` (0.7.0-beta.23 now; 0.7.0 stable due this month, migration
from 0.6 is "minimal API changes" — starting on the beta avoids migrating
twice). Provides native-protocol streaming, tool calls, reasoning content,
prompt caching, 26 providers. Default provider/model comes from config.
Provider keys come from the secrets vault through `secrets::Handle`, read
per request (37 §3.6); `credentials.yaml` is gone.

Rejected: `async-openai` (one provider), `llm-chain`/`rig` (framework
opinions we would fight).

**Cursor backend** (added in 05 §2.5, as library `cursor`): v0 did not
include Cursor; it was added because Cursor's AgentService is
Connect-RPC/protobuf over HTTP/2 — genai has no adapter and the protocol is
not OpenAI-shaped. Crate `cursor` is that adapter, reached only through
`agent::backend` (12 §6). Rejected: upstreaming to genai (protocol
unstable); tonic (protoc, heavy).

Actor `Agent` per session. Loop (oh-my-pi shape):

```mermaid
flowchart LR
  UI -- tell UserInput --> Agent
  UI -- tell Steer --> Agent
  Agent -- publish TextDelta / ToolCallStarted / TurnFinished --> Bus
  Agent -- ask Invoke --> Registry
  Registry -- ask Approve --> Approval
  Approval -- publish ApprovalRequest --> Bus
  UI -- ask Resolve --> Approval
  Registry -- ToolOutput --> Agent
  Agent -- append --> Store[(sqlite)]
```

- `UserInput { session, text }` starts a turn. `Steer { session, text }`
  queues a user message that is injected after the current tool batch — the
  oh-my-pi steering semantic, not a cancel. `Cancel { session, keep }` aborts
  the turn and its running descendants; `keep: Some(text)` (76 §7, added
  2026-09-28) names the prefix of the in-flight reply the user already
  received, which the loop persists as the round's assistant message before
  stopping with `stop_reason: "interrupted"` — no recovery note, nothing else
  added. `keep: None` drops the streamed text as before; descendants always drop.
- `genai::exec_chat_stream` events map 1:1 to published events
  (`TextDelta`, `ReasoningDelta`, `ToolCallPending`, `ToolCallStarted`, `ToolCallFinished`,
  `TurnFinished { stop_reason, usage }`). No buffering in the agent except
  tool-call arguments, which genai only delivers parsed in `StreamEnd`
  (`with_capture_tool_calls(true)` is mandatory; chunks carry cumulative
  partial JSON strings). Those partial strings are republished as
  `ToolCallProgress { call_id, args }` (35 §3.6, added 2026-09-16):
  coalesced to at most one event per 250 ms per call, not persisted — a
  `writing report.pdf… 3.2 KB` row for a long `show{content}`, never a
  dispatch.
- Tool calls in one assistant message run concurrently (`join_all` on
  `ask(Invoke)`); results appended as one tool-response message. `shell`
  returns within `tools.job_grace_secs`; the process continues as a job and
  its result arrives as a `<job_result>` input (14). PTY jobs (22, added
  2026-09-14): `start`/`send`/`screen`/`wait` run a command on a
  pseudo-terminal with a rendered 120×40 screen the model reads instead of
  the bytes; same `Jobs` actor, stdin, no deadline. Browser (23): fifteen
  `browser_*` tools drive an embedded obscura isolate per session;
  screenshots return as image parts of the tool result; alongside it
  `scrape_url` / `crawl` / `map_site` (38, added 2026-09-17) read a page or
  walk a site to markdown as runtime functions — plain fetch first, that
  isolate only for thin pages. Routes (44): three `site_*` runtime
  functions learn a page's XHR routes from the isolate and call them
  without one; `ReadOnly`, safe methods only. `message_user`
  (24, added 2026-09-14): text plus files to the user on Slack or Signal,
  out of band; the session's bound thread, else every channel's owner,
  via a `UserSink` registry the two plugins fill at start
  (`RegisterUserSink`). `RegisterNode` (32 §6.5) is the second message of
  that shape — a higher plugin hands `agent` a trait object: `nodes` sends
  a `Dialer` per paired machine so `spawn_subagent{agent: <node>}` runs
  there as an ACP child over a link conn. Computer (27):
  eight `computer_*` tools see and drive the user's desktop — one composite
  screenshot of every display as an image part, enigo input on one
  thread, `Risk` as the only gate. `ask_user` (added 2026-09-15): the
  model's multiple-choice questions to the user, an `AskUser` actor with
  the same shape as approvals (`AskRequested`/`AskResolved` on the bus,
  `answer_ask` over RPC; dismiss cancels the turn); TUI and desktop show
  the questions, Slack as Block Kit cards, Signal one question per text.
  `show` (35, added 2026-09-16): the model's file-to-user display — one
  tool, kind by extension (`.md`, `.csv`, `.png`, `.svg`, `.pdf`, …),
  `path` for a file that exists or `content` + `name` to write one under
  `<data_dir>/artifacts/`; `.pdf` compiles markdown or Typst in-process
  and the page-1 image comes back to the model; the `show` tool card *is*
  the artifact card in every frontend, joined by `call_id`.
  `todo` and `python` are loop-local (dispatched by the turn, not the
  registry; `07 §5`).
- Every `ChatMessage` is appended to the session store before the next
  request; history is append-only within an epoch and compaction opens a
  new one. Resume = latest `epochs` row's head + messages from its
  `tail_from` (`07-context.md` §8.4), rebuild the frame. `/clear` is an
  epoch with an empty tail (11 §2.4, added 2026-09-13): the conversation
  leaves the frame, the session and its rows stay. `/undo`, edit and
  regenerate move `cut_at` to a turn start; the next write commits it
  (07 §8.8, 29). Fork copies the visible rows and epochs of a session into
  a new one (29 §3): no message tree — rejected because a tree store plus
  a branch switcher buys nothing the fork does not. `/shake` (48, added
  2026-09-18) is the one user-authorized edit of the frame that is not a
  cut: the agent's session actor, idle and native only, writes exclusion
  masks beside the rows/head it keeps (`messages.excluded`,
  `epochs.excluded`, migration `0010_context`) and bumps
  `sessions.context_revision` in the same transaction, then installs the
  effective frame and publishes `ContextChanged`. The original rows are
  untouched archive: raw readers (turns, undo/redo, fork, search) see
  them, effective readers (`Store::frame`, the `/shake` inventory) apply
  the masks, so a removed occurrence stays out through resume and fork.
  Nothing prunes automatically and no tool exposes it to the model.

**Session store**: `sqlx` 0.9 sqlite, inside the agent crate (only the agent
writes it; UIs read via `ask(ListSessions)`/`ask(LoadSession)`). Tables:
`sessions(id, created_at, updated_at, title, model, …)` (`updated_at` = last
append; `list_sessions` orders by it),
`messages(session_id, seq, role, body_json, excluded, vision)`,
`epochs(session_id, n, at_seq, tail_from, head, created_at, excluded)` (`07 §8.4`;
`excluded` and `sessions.context_revision`: 48 §4.1; `vision`, the typed
observation record on a vision-fallback note, `0014_vision`: 52 §6).
`sqlx::migrate!`.

**AS BUILT — session lifecycle, project metadata, model cost, and terminal
observation (51; implemented 2026-09-19, automated checks recorded in 51 §Status):**
[`51-session-lifecycle-costs-and-terminals.md`](51-session-lifecycle-costs-and-terminals.md)
specifies private root trees that never enter the durable store, one exact
nullable project label, native per-call and remote cumulative cost provenance
with recursive child rollups, and authoritative styled read-only windows for
agent-created PTYs. It keeps policy
and storage with their current owners and uses the same composed RPC surface
in every frontend; it does not add a project/workspace service, billing service,
terminal broker, generic resource registry, or delete-after-persist privacy
path. Accepted with the evidence recorded in 51 §Status; as-built deviations
from the design body are listed there.

**Vision fallback** (52, built 2026-09-19): `agent.vision_model` is a
title-style setting (`/vision`, `vision_model`/`set_vision_model` RPC, shared
Settings › Agent loop row). `backend::supports_images` decides whether the
session's main model can receive images through its backend (Cursor cannot);
`ModelInfo.image` reports that effective value. An image-capable main model
takes the native path untouched. Otherwise, before a round, a summary
compaction or a harvest, `Turn::prepare_images` projects every image to a
stable text marker, asks the main model (no tools) what it needs to know,
sends that question plus the images to the fallback (no tools), and appends
one user-role `<vision_observation>` note with typed `messages.vision`
metadata; `VisionProgress` events and `HistoryEntry::User.vision` expose it.
Original images stay in history; unset fallback yields markers plus a
`<vision>` notice. Agent-owned model adaptation, not a plugin or peer. The
same change made Python inner-tool images and MCP image blocks survive as
image files. Verified on the OpenAI-compatible and native Ollama shapes only
(52 §11).

**Skills** (phase 2): markdown files with front matter (`gray_matter`) under
`<data_dir>/skills`; the agent lists names+descriptions in the system prompt
and loads a body on `ask(LoadSkill)` from the model via a builtin tool. The
human hands one over with `/skills` ⏎ or `/<skill> [words]` (`UseSkill`: the
body as a `<skill name>`-wrapped user input); the set in the frame this
epoch is `SkillsChanged` / `Loaded.skills`, shown as a status badge (04
§2.4, added 2026-09-13).

**Subagents and peers**: detached — `spawn_subagent` returns at once, the
child's result arrives in the parent as an input, peers talk via
`send_message`. Design, limits and events: `01-config-and-subagents.md` §2 as
amended by 50.

**Agent communication (50; implemented 2026-09-18, verification pending):**
[`50-agent-communication.md`](50-agent-communication.md) supersedes 01's
parent/direct-child-only addressing, pair-keyed reply waiters and
unconditional result injection. Default-off `agent.communication` is a global
ceiling with an inherited per-session opt-out (§4); while off there is no
discovery, send, spawn or automatic child-result injection, and accepted but
unconsumed peer input is `suppressed`. `discover_peers` returns canonical
addresses (`session:<uuid>`, `peer:<name>`) within one enabled root tree, or
across roots that both carry the persisted `owner` scope; unknown UUIDs fail
rather than falling into `Agents::session`'s create-if-missing. Every peer
message and child result is one durable exchange row in the agent store
(`store::communication`): harness-minted UUID, authenticated endpoints from
`ToolCx`/credentials (never message text), typed `InputOrigin`, acceptance
committed before it is acknowledged, exact `reply_to` matching, and a
`PeerReceipt` state `accepted | consumed | replied | suppressed | failed |
unknown` where `accepted` means committed to the recipient's intake, not
read. A live communication generation is rechecked at exposure, admission,
consumption, network dispatch and reply routing (50 §8); cancellation is
per request scope; restart makes unconsumed work `failed:
interrupted_by_restart` and auto-runs nothing. The network boundary is the
`a2a` plugin over the official Rust A2A SDK (§10; young, accepted by the
user under 50 §3.4's waiver); its listener runs only when both `a2a.enabled`
and the global switch are on. The code paths are in the tree; 50 §12's gates
and runnable checks have not been recorded, so none of this is as-built
until that record lands here.

## 6. Tools plugin

Crate `tools`: registry, approval gate, builtin tools, MCP source.

**Shell**: `brush-core` 0.5 + `brush-builtins` 0.2 (`brush_core::Shell`).
brush-core ships **zero builtins**; without brush-builtins `cd`/`export` are
"command not found" while `echo` silently works via `/bin/echo`. Build with
`default_builtins(BuiltinSet::BashMode)` minus the interactive-only set
(`bind history fc complete compgen compopt`), `ProfileLoadBehavior::Skip`,
`RcLoadBehavior::Skip`. One persistent `Shell` per session (cwd, env,
functions persist across calls — the oh-my-pi "persistent shell" behavior).
Output capture: per call, `std::io::pipe()` for stdout and stderr set on
`ExecutionParameters::set_fd(1|2, ..)` (not the shell's persistent open-file
table; in-memory `OpenFile::Stream` becomes `Stdio::null()` for external
processes), reader drained on `spawn_blocking` *before* awaiting
`run_string`, `params` dropped after to close the writer. `tokio::time::timeout`
around the call: dropping the future leaves the `Shell` intact and reusable,
but the external child is **orphaned** (brush spawns without `kill_on_drop`
and does not expose the foreground pid). v0 runs each call under
`ProcessGroupPolicy::NewProcessGroup` and `killpg`s on timeout; if brush
lacks the hook, that is the first `[patch.crates-io]`.
Children get `/dev/null` on fd 0. With the TUI's tty inherited as stdin,
brush makes a new-group child `tcsetpgrp` itself into the foreground; under
the TUI that stops it with SIGTTOU and the turn hangs (and the blocked pipe
drain then pinned process exit — `main` now `process::exit`s after the flush
sleep instead of waiting for the runtime). Tools never read the terminal.
The approval prompt shows the command verbatim (`describe` in the TUI), so
the parse-only shell that used to summarise it into command names is gone.
Job output is scrubbed of vault values per chunk and once whole before it
reaches the log, the bus or the model (37 §3.4).

Rejected: `std::process::Command("bash", "-c")`: no in-process state, spawns
a subprocess per call.

**Filesystem**: `read_file`, `write_file`, `list_dir`, `grep` (`ignore` +
`grep-searcher`: gitignore-aware walk, regex, `path:line: text`), `edit`
(exact-string replace, exactly-once unless `all`) — thin,
`Risk::ReadOnly`/`Mutating` (12 §10).

**MCP client**: `rmcp` 3.2 (official SDK; stable spec 2026-07-28). One
`McpServer` actor per configured server (`TokioChildProcess` stdio or
streamable HTTP). On start it lists tools and registers each into
`ToolRegistry` under its remote name (01 §1.4). A name offered by more than
one running server, or by a native, registers as `<server>__<name>` for each
server offering it (`mcp.rs` `register`), so every server keeps its own
slot; the prefix drops when the clash does. `Risk` comes from the server's
tool annotations, overridable in `mcp/config.yaml` (12 §5). Invoke forwards
`call_tool`.

## 7. RPC plugin

Library: `jsonrpsee` 0.26, `server` + `macros` features, WebSocket on
`127.0.0.1:<port>`, bearer token from `<data_dir>/token`.

The RPC layer is generic glue, not a second protocol:
- **Methods** live beside owner contracts and use actor lookup plus `ask`/`tell`,
  authorization and owner-local helpers. There is no central `Api` trait.
  `rpc::infra::InfraApi` owns `ping`, `client_log`, `rpc.capabilities` and
  `rpc.discover`. `rpc_compose::api::CompositionApi` owns `info`, `search`,
  `search_refresh`, `doc_resolve`, both event subscriptions, `set_event_focus`
  and the two config-flag methods.
- **Legacy subscriptions** = `subscribe_events(session?, descendants?)`
  yields unchanged inner event JSON. Many streams use a `type` discriminator,
  but some are plain structs or use adjacent tags; no universal event enum
  or globally unique inner tag is assumed. `descendants: true` widens the
  filter to the session's subtree, including child announcements (19 §2.2).
- **Topic subscriptions** = `subscribe_topics(topics?, session?, descendants?)`
  yields `{topic, version, event}` over that same single owner-declared feed.
  Topics are exact strings: null selects all declared topics, [] no event data;
  unknown topics select nothing. `rpc.stream` version 1 controls always arrive:
  PendingPrompts first, then Lagged followed by a fresh snapshot after loss.
  Snapshots contain only selected prompt families admitted to the connection.
  Child enrollment and privacy run before topic selection, then focus and backlog.
  The legacy sink remains indefinitely and emits only unchanged inner JSON.
  Unknown old-peer payloads remain legacy-only; paired-engine bytes are unchanged.
  Both streams remain live-only and lossy (1024 ring, 8192 non-delta backlog,
  40 ms delta flush), not durable replay or bounded producer backpressure.
  Artifact/update count external RPC stream leases, never local feed receivers.
- Params/results and event payloads remain owner types. Owner-trait descriptors
  and registered event schemas define discovery and the generated TypeScript
  client; there is no central RPC `ts-rs` catalog.
- Communication (50 §10; implemented 2026-09-18, verification pending):
  `get_communication`/`set_communication`/`set_peer_scope`, `list_peers`,
  `list_peer_messages`/`peer_message`, `answer_peer_request`,
  `a2a_status`/`reload_a2a`; events `CommunicationChanged`,
  `PeerMessageChanged`, `PeerDelivered`, `A2aChanged`. Same thin-ask shape;
  effective state and blocked reasons come from `Agents`, never a frontend
  guess. No per-session peer ACL rides on the console token: a remote agent
  never receives it.
- Dictation (54 §8): `dictation_prewarm`/`dictation_start`/`dictation_stop`/
  `dictation_status` — asks on the `voice` plugin's `dictation` actor;
  local frontends only (a relay peer gets "microphone is on the harness
  host"); text arrives as `VoiceEvent::DictationText` on the subscription.

Rejected: raw bus envelope over the wire (couples internal type layout to the
wire, no request semantics without reinventing JSON-RPC); `tonic` (no
webview story without grpc-web).

### Method registration and composition

The outer `#[rpc_core_macros::rpc_descriptors(...)]` attribute sits before
jsonrpsee's `#[rpc(server, client)]` on each owner trait and emits lazy
descriptors from those same declarations. `rpc-core` re-exports the attribute
for neutral `rpc` use. Descriptors retain wire names, ordered parameters,
aliases, results, subscription items and subscribe/unsubscribe/notification
names; injected connection extensions and subscription sinks are not wire
parameters. `JsonSchema` callbacks use the consumer's generator.

An owner factory returns `rpc_core::DescribedModule`, pairing its executable
module with its descriptors. Owners with several leaves combine only their
own modules through `rpc_core::merge_described`. Both construction and merge
audit exact descriptor/registered-name equality, including aliases and
unsubscribers; empty composition, duplicates, missing metadata and extra
metadata fail rather than silently reducing the catalog.
`crates/theuth/src/main.rs::rpc_composition` contains the one all-owner list.
Its `rpc_module` exposes the executable module through
`rpc_core::ModuleFactory`, threaded explicitly through socket, Noise, mesh,
ACP, MCP, local TUI and attached takeover. Transports do not choose a hidden
aggregate. `rpc-compose` registers only its own composition methods.

**Adding a method.** Add its declaration and implementation to the acyclic
owner's RPC trait, retaining the descriptor attribute and owner DTOs'
`JsonSchema` derives. For example, `crates/schedule/src/rpc.rs` pairs
`RoutinesApiServer::into_rpc(server)` with generated `rpc_descriptors()`.
Include a new leaf in that owner's `rpc_module`; add a main merge entry only
for a new owner. Expose its generated client through
`rpc_compose::api::clients` when needed, then review the schema diff below.
Do not add plugin dependencies to `rpc`.

### Owner-declared event bridge

`wire::WireEvent` supplies stable `TOPIC`, `VERSION` (initially 1), JSON
serialization and `EventPolicy`. `wire::RuntimeWire` extends the Runtime
plugins already receive: owner declaration helpers await
`register_wire_event::<E>()`, including when the integration is disabled.
Repeated identical declarations are idempotent; topic/type collisions and
source/event mixing fail. `Plugin::declare_wire` runs before producers;
existing start-time declarations remain safe repeats after freeze.

One generic `WireHub` per Runtime subscribes to registered Rust types on the
existing bus. It projects and serializes events in bus-processing order into
a shared `Arc<wire::WireFrame>`: descriptor, inner JSON and policy.
Subscription code uses policy for session/parent/child admission, child
enrollment and wanted exceptions, then topic/focus filtering; the generic
backlog coalesces by policy, not a list of plugin types. Policies preserve
current top-level-field semantics, not nested-scope privacy or stronger delivery.
`EventDescriptor` holds a lazy schema callback; `wire_schema()` returns the
catalog without generating schemas per event.

Owner exceptions remain owner-local: `tools` uses
`register_wire_event_with` for stateful cell-kernel job suppression across
typed and relayed inputs; `sessionsync` uses `register_wire_source` to turn
its relay carrier into `WireIngress`. Known topics retain their raw fields
except where an owner projects them; unknown old-peer payloads use
`WireIngress::Legacy` with no fabricated schema/version. Nothing republishes
those inner values onto the typed bus. No central typed `bridge.rs` remains.
PTY, document and cell-attach subscriptions keep their separate item schemas
and transport/buffering rules; they are not folded into the lossy event feed.

**Adding an event.** Implement `WireEvent` beside the owner's serializable
`JsonSchema` type, choose an owner-qualified topic such as `agent.events` or
`schedule.events` (not its inner `type` tag), and register it in the owner's
declaration helper before producers start.
Use default policy unless the event needs explicit admission/coalescing flags.
The existing plugin hook supplies the declaration; neither core nor export
gains an event-type list. Preserve supported shapes when introducing an
incompatible topic version, then review the snapshot.

### Discovery, audiences and compatibility

The connect handshake is fetched, never an unsolicited push:
`rpc.capabilities()` with no arguments returns
`{serverVersion, protocolVersion:{major:1,minor:0}, schemaHash, plugins:[{name}]}`.
A client fetches no-argument `rpc.discover()` on a hash miss; it returns the
OpenRPC 1.3.2 document directly, using JSON Schema Draft 7.
The document includes method schemas, `components.schemas`, and `x-theuth`
extensions for declared plugins, subscriptions, topic/version events, the
envelope and delivery semantics. Input schemas describe accepted JSON; output
schemas describe emitted JSON, with deserialize/receiver schemas alongside.
Nullable positional slots before required arguments still need null
placeholders; only a trailing omittable suffix may be omitted.

`declare_plugins` freezes event installations before composing the actual
modules; `rpc_core::freeze_discovery` stores three immutable views before any
plugin starts. Owner and linked-device audiences share `DiscoveryView::Owner`,
excluding mesh-only `peer_deliver`, `a2a_forward` and `link_mesh_id`.
Authenticated mesh dispatch selects `DiscoveryView::Mesh`, the full surface.
Guest identity takes precedence over any view marker: `DiscoveryView::Guest`
projects through `rpc_core::GUEST_METHODS` before schema generation, removes
the global event catalog and unreachable schema roots, and retains only
declared plugins owning visible methods. Schema visibility grants no
authorization, document membership or service readiness.

Frozen replies share pre-serialized JSON and summary handles; requests do not
regenerate schemas or copy the document tree. `schemaHash` is SHA-256 over
compact canonical whole-document JSON; build version stays outside that
document. `rpc_core::DiscoveryCache` requires a fresh summary per negotiation,
verifies hashes, summary agreement and local references on misses, and keeps
current/previous documents for one authenticated endpoint/view. Identity/view
changes clear the cache. Only method-not-found on capabilities selects legacy;
transport/auth/parse/hash failures do not. Rust WebSocket attachment and node
control connections negotiate before ordinary calls.

The reviewed baseline is
`crates/theuth/tests/fixtures/wire/openrpc-v1.json`.
`crates/theuth/tests/wire_schema_snapshot.rs::wire_schema_snapshot` compares
it with ignored `bindings/openrpc.json` using
`rpc_core::compatibility::classify`, then requires exact document equality.
Removed/changed contracts fail; additive/documentation changes still require
deliberate acceptance. Unsupported changed schema constructs fail closed for
review. Resolving references avoids treating a component rename as a wire
break; an opaque JSON schema cannot expose semantic changes.

Export/review recipe (no live engine, stores or listeners):

```sh
just wire-schema
cargo test -p theuth --test it -- wire_schema_snapshot::
# Review the classified diff; preserve old ABI or obtain explicit major-cut approval.
just wire-schema-accept
```

The binary export uses the production declaration pass and merge list with
`engine_plugins(true, true)`, exporting the full mesh view. It also writes
sorted `bindings/methods.json`, both surface catalogs and
`bindings/client-auxiliary.json` for owner-supplied client error/surface schemas.
No second export-only owner list exists.

### In-process and ACP consumers

**Second in-process consumer.** The `link` plugin (31) dispatches each
decrypted device request into the same `jsonrpsee::Methods` the socket
serves, through `Methods::raw_json_request`
(`rpc_compose::methods(rt, module)` builds it; `crates/link/src/conn.rs`) —
no loopback socket or bearer token. Both consume the Runtime's one generic
wire feed, not a second typed bridge.
`put_attachment(bytes, ext)` / `get_attachment(path)` are owner RPC methods
(base64; `<data_dir>/{attachments,browser,computer,artifacts}` only) because
a phone is not on the harness host (31 §6.4). `list_artifacts(session?,
descendants?)` (`null` session = every session, for the desktop explorer)
and `export_artifact(id, dest)` (35 §3.5, added 2026-09-16)
are the two asks on the artifact actor; the desktop's `resolveFile` fetches
artifact blobs and previews through `get_attachment` unchanged.

**ACP.** `t --acp` speaks the Agent Client Protocol on stdio
(`rpc_compose::AcpPlugin`, `crates/rpc-compose/src/acp.rs`): the same actor lookups as the
methods above, a bus-subscribed `Relay` translating
`AgentEvent`/`ApprovalRequested` into `session/update`/`session/request_permission`.
Editors (Zed et al.) are frontends without a Tauri build; the jsonrpsee
surface stays for the TUI and config menus. Design: doc 06 §4.

### Generated desktop/iOS client

Desktop and iOS use the same generated TypeScript client in the shared Tauri
webview, over the existing local WebSocket and authenticated Noise relay
transports. Generation replaces handwritten wire catalogs, not transport or
reconnect logic; native companions remain separate consumers of the wire ABI.

**Generation.** `crates/desktop/ui/scripts/generate-wire.mjs` requires the
checked-out composition's `bindings/openrpc.json` and
`bindings/client-auxiliary.json`; missing inputs fail. The pinned dev dependency
`json-schema-to-typescript` 15.0.4 emits owner/direction-scoped modules into
ignored `bindings/typescript/`. Generated `client.ts` exports `MethodMap`,
`Api`, `makeApi`, ordered positional argument tuples, topic/version payloads,
raw receiver types and subscription metadata. `receive.ts` holds receiver
adapters; `components.json` maps schema identities to scoped exports.
Unknown remotely advertised methods never become generated executable bindings.

```sh
just ts-desktop
```

Its `just ts` dependency runs the declaration-only `just wire-schema` export,
installs UI dependencies and invokes `bun run wire:generate`; `ts-desktop`
stages the generated modules into `crates/desktop/ui/src/rpc/bindings/` with
`methods.json` and both surface catalogs. These ignored outputs are generated
before UI compilation, not committed mirrors. The handwritten RPC
`api.ts`, `events.ts`, `extra.ts` and central `rpc-compose` TS exporter are gone;
unrelated owner `ts-rs` derives remain.

Owner schemas account for actual serde bytes:
`wire::serde_type_tag::<Self>` supplies the required serialized `type` constant
that schemars otherwise omits for named tagged structs, without changing
serialization. The generator normalizes object properties beside schema
combiners into an explicit conjunction before TS compilation.
JSON integers remain JavaScript numbers, with the existing
`Number.MAX_SAFE_INTEGER` precision ceiling; this is not a bigint/string
protocol migration.

**Receiving.** `scripts/receive-adapters.mjs` under the desktop UI emits one
walker and generated shape/profile tables from bundled output/receiver pairs.
Raw receiver types preserve optional serde-defaultable and Option fields;
`makeApi` returns normalized emitted-shape models. The walker fills only
missing fields required by the emitted shape, using declared serde defaults
or implicit missing-Option-to-null semantics. Optional emitted fields stay
optional, explicit null survives, and object defaults are cloned only on
omission. It walks nested arrays/maps/tuples and conservatively selected union
branches, updates parsed values in place, and retains extra fields.
The same profiles serve method results, topic payloads, direct stream items
and typed `receiveComponent` calls for optimistic/UI models. They do not reject
unknown payloads or guess ambiguous union branches, and do not replace owner
validators. Remote discovery stays inert support
metadata, never a source of executable adapters.

**Connection readiness.** `crates/desktop/ui/src/rpc/client.ts::RpcClient`
puts one readiness barrier above both transports. Every authenticated open
starts a generation and raw internal `rpc.capabilities`; `rpc.discover`
runs only on a hash miss. The client's private cache retains at most two
verified documents for its fixed transport/engine context, not a global
engine catalog. Hash verification uses the raw canonical result bytes, not
JSON parse/stringify, which would round numeric lexical forms.
`rpc/discovery.ts` validates protocol major, OpenRPC framing, unique identities,
local references and summary/document agreement. Auth, framing, hash, protocol
and transport failures fail readiness; only discovery `-32601` selects explicit
legacy mode. Ordinary calls, subscription reissue and initial info publication
wait for readiness. Reconnect rejects old barriers/work and clears subscription
IDs; generation checks fence negotiation, asynchronous hashing and replies.
Each engine's connection store mirrors its discovery state. Missing advertised
methods fail locally with `UnsupportedCapability`; an ordinary remote `-32601`
marks that method unavailable without downgrading the whole connection.

**Topics and feature requirements.** `rpc/topics.ts` validates routing
discriminants, then selects generated `TOPICS` by exact topic/version before
interpreting inner tags; the queued store event retains that identity.
Known untagged families do not acquire a mandatory synthetic tag.
Unknown notification methods/IDs/topics/versions/variants are ignored;
malformed routing has bounded diagnostics. Legacy bare tags route only when
their bundled ownership is unambiguous. Direct PTY/document/cell items use
the same receiver profiles while keeping their independent streams and initial
snapshots; subscription IDs bind before resolving the response promise so an
immediately following item is not lost.

Panels declare `Requirements` beside their UI in feature-local
`requirements.ts` modules: methods, topic/version keys and schema field/enum
requirements, not a transport feature matrix or guessed engine version.
`rpc/capabilities.tsx` supplies `useSupported`, `useQuerySupport`, `Capability`
and `withCapability`: unsupported entry points hide, queries are disabled,
and direct routes render the accessible `Unavailable` state before mounting
the panel. Index/detail requirements remain separate; independent queries
retain independent guards. Explicit legacy mode permits targeted ordinary
query probes but fabricates no complete capability set. Core chat stays
available independently of advanced features; private/endless session modes
require their actual input fields/values and are checked again before creation,
never silently downgraded.

Step 10a/10b's client cutover is built; step 10c desktop/iOS packaging and live
reconnect smoke remain unperformed. Clients and engines move together under
Sky's coordinated-upgrade ruling: mixed old/new-version smoke is not a release
gate, while the client's tolerance machinery remains.

## 8. Terminal UI plugin

Library: `iocraft` 0.9 (declarative, flexbox via taffy, hooks;
runtime-agnostic — `use_future` takes any future). Ink-like model matches
the oh-my-pi rendering approach.

The TUI is a control plane over the same actor commands RPC exposes. Its
single topic intake reads shared `wire::WireFrame`s locally, or one
`subscribe_topics(null, null, null)` stream when attached. Only method-not-found
selects the old engine's bare `subscribe_events` ABI; no mirrored bus copy runs.
The TUI uses generated owner client traits from `rpc_compose::api::clients`
over `rpc::client::Local::new(rt, module)` or a remote WebSocket. Local
dispatch uses jsonrpsee `Methods` in-process: no loopback socket or bearer
token; takeover retains the same injected method factory.
The local `rpc_compose::topics::LocalStream` subscribes before initialization and shares
the hub's JSON pending-prompt/loss producer: PendingPrompts first (including
empty sets), Lagged then an authoritative snapshot after loss. Live local
frames are never reserialized by the TUI, and local intake does not acquire an
external-RPC renderer/liveness lease. A gated local JobEvent-only subscriber
preserves cell-kernel visibility; the filtered tools.jobs frame is not also
delivered locally. TUI takeover retains the original method factory.

### Component registry and core ports

`crates/tui/src/components/mod.rs` defines the TUI-local `Component` trait:
associated `Msg`, declaration, borrowed topic decode, synchronous update,
owned view and next wake deadline. `Registry` erases component storage and
local reply bodies, not owner message definitions. Interests select exact
topic/version and optional inner variants; matching recipients receive the
borrowed frame once in registration order. Unknown topics/versions/variants
do not reset the connection.

`crates/tui/src/components/registry.rs::compose` is the sole fixed registration
list. `configured` seeds model/advisor defaults from startup info and runtime;
`builtin_with` supplies app/interactive options and `builtin` supplies defaults.
Its insertion blocks group all 34 built-in panels; they
are composition locations, not presentation priority. Registration rejects
duplicate ids, slash names/aliases, equal-class bindings and wrapper ownership.
Explicit `HeaderSlot` and `StatusSlot` positions preserve chrome order;
`model::command_rank` orders help/completion/dictation vocabulary independently
of registration order.

All 34 assigned panels are components under `crates/tui/src/components/`,
including the final `models`, `aws`, `vision_settings`, `advisor`,
`skills_prompt`, `acp`, `providers_login` and `agents_board` owners.
Picker caches, provider wizard/login state, advisor cards, board rows, RPC
effects and feature rendering/plain output live with those owners, not in
central model events/commands or render branches.

`Model` retains transcript/composer, applied model/effort/harness metadata,
canonical `AgentInfo` membership, approvals/asks, private-tree admission,
turn/cancel state, navigation and watch/read-only labels. The board borrows
canonical descendants; unmounting it cannot remove membership, prune prompts
or change subtree cancellation. `crates/tui/src/topics.rs::residual` decodes
only the shared agent stream and core approval/ask streams; login completion
belongs to `providers_login`. No bus republishing or schema-generated Rust
DTO cutover is implied: the aggregate `tui` crate still depends on owner
crates, under its ratchet.

`CoreView` borrows selected session/project, accepted membership and prompt
identities, transcript and applied settings, including the once-decoded core
agent event. Its `descendant_event` flag uses core's canonical admission
predicate, not visible board rows, so ignored hidden-child spawns and unknown
observed parents cannot reset owner chrome. `SessionMembers::agent_info` and
`visit` lend existing canonical metadata without a second inventory cache.
Owners do not receive `&mut Model`. `CoreAction` defers
navigation, session adoption, editor and transcript mutations until registry
borrows end. `Cx::spawn` and `Cx::spawn_request` queue generic effects against
the current engine; owner-local request/reply enums stay in components.
Concurrent requests and ordered PTY input use `Lane::Concurrent` and
`Lane::OrderedInput`. Mutate/re-list transactions remain one effect.
`LocalReply` is fenced by stable slot generation and engine epoch; unmount
tombstones the slot and removes its interests. `Cx::send_to<C>` and
`Model::component_message<C>` deliver typed addressed messages without mutable
peer access; delivery resolves a mounted owner in the same engine epoch.

The ports separate owner presentation from canonical core state:
- `Surface::Header`, `Status`, `SessionBadge`, `PromptBadge` and `Activity`
  place chrome among existing core segments, not in mount order.
  `StatusSlot::BeforeQueue` puts the idle-agent contribution before queued
  input; `Surface::BeforePinned` reserves the live board's rows after queued
  input and before pinned content. `ViewCx::session_badge` projects existing
  session badge text read-only, without registry/peer access.
- `ComposerMode::{Default, ReadOnly, Hidden}` keeps App's editor mounted.
  Intrinsic capture orders Hidden before ReadOnly before Default; replacement
  composer headings give ReadOnly precedence over Hidden.
  Composer-backed `Editor` supplies hints/masking; separate editor widgets
  receive a rendered input element and typed callbacks, never its handle.
- `Surface::EntrySummary` replaces existing running/pending text without extra
  rows. `Surface::Entry`, `Component::entry_height` and `Registry::entry_layout`
  share geometry with scroll/window measurement. `EntryOperation::{Open,Toggle}`
  addresses stable call ids; unclaimed operations retain raw core fallbacks.
- `TranscriptCard` owns rendered markdown, stable UUID, named replacement group
  and literal/plain metadata. Only the newest card in a group accepts body
  replacement; `CoreAction::InterjectCard` inserts above the live tail.
  Wrapper owners project accepted history and live injected rows through the
  same registry port, preserving source order and unowned fallback.
- `Component::history_entry` and `history_plain` project owned canonical history
  rows; unclaimed rows retain core formatting. `session_hidden`, `turn_hidden`
  and `entry_toggleable` expose admission/disclosure decisions without owner
  DTOs. `CoreAction::Descendants` installs refreshed membership through core's
  existing reseed/private-tree/prompt-pruning policy; `InterjectError` preserves
  streaming-tail insertion without generic command-failure transitions.
- `View::Element` gets a fixed-height, non-shrinking wrapper in `ui.rs`.
  `View::IntrinsicElement` reserves the same explicit row budget but preserves
  the widget's size-to-content/default-shrink behavior: a sole intrinsic view
  is returned directly; mixed/multiple views use an intrinsic outer column.
  The live agents board uses this port, not the fixed wrapper.

Focus remains at the existing imperative input boundaries: terminal capture
precedes global Ctrl-C, spoken capture preserves its existing approval/key
predicates, and secret input precedes ask-user. `Registry::modal` also honors
`captures(FocusClass::Modal)` at the existing modal keyboard boundary, so a
provider login menu can capture keys while retaining its masked wizard/editor.
Intrinsic captures need not displace exclusive focus;
`Lifecycle::FocusLost` closes a displaced surface without discarding its cache.
`Lifecycle::SessionRefreshRequested` marks existing selected-session membership
refresh points on resume, engine reselect and loss recovery; the board owner
performs the list effect and returns canonical descendants through core.
Other lifecycle notifications handle session reset/read/history acceptance,
prompt changes, image attachment, engine replacement and shutdown. Generic
errors retain cross-panel pending-state effects; an inline error claim
suppresses only the final transcript entry, not existing failure transitions.

**Adding a panel.** Put state, local messages, typed RPC effects, topic/legacy
decoding, slash/bindings and view/plain formatting in its component module.
Register it once in `registry.rs::compose`'s appropriate insertion block and
declare only the topics it consumes. Reuse the neutral core/layout ports and
explicit order keys; do not add feature variants to `UiEvent`/`Command` or
extend the residual decoder. Choose `View::IntrinsicElement` when preserving
an old widget sized to content/default shrink, and `View::Element` only when
fixed-height, non-shrinking allocation is intended; `rows` is the actual
reserved budget, not a zero-for-intrinsic sentinel. Remove old
reducer/executor/render/print hooks when moving a responsibility. Keep
generation/session guards on late replies, canonical membership independent
of presentation, keyboard precedence and value-free secret output.

Known open layout issue: the wire-refactor notes' `s11t5/intrinsic-audit.md` reports 29 `Element` surface bindings across 22 owners still using fixed wrappers, with short-terminal allocation/clipping risk and visual impact unverified.

The line printer emits `Plain` output against pre-event state, not appended
entries; `-p` ends on its selected root TurnFinished, generic Error or
`Plain::Finished` from settled search, not every successful feature reply.

Input: `TextInput` is multiline with `newline_modifiers: SHIFT` (our iocraft
patch, `[patch.crates-io]`): plain Enter submits, Shift+Enter inserts a
newline. Shift+Enter is only distinguishable under the kitty keyboard
protocol, so the app pushes `DISAMBIGUATE_ESCAPE_CODES` after iocraft enters
the alternate screen and pops it on quit; Ctrl+C is routed through the app
(`ignore_ctrl_c`) so that teardown always runs. Mouse capture is off
(`disable_mouse_capture`): the terminal's own selection works, and Ghostty's
copy-on-select copies on release without any code here. The wheel still
scrolls: without mouse capture the terminal sends ↑/↓ for it (alternate
scroll mode), which the transcript takes while the editor is one line;
PgUp/PgDn page. The box auto-grows
with `flex_shrink: 0`, otherwise a full transcript squeezes it back to three
rows. Bracketed paste is on (second iocraft patch: `TerminalEvent::Paste`):
a paste lands at the cursor in one piece with `\r` normalised to `\n`; one
over five lines or 400 chars is held in `Model::pastes` and the box shows
`[⎘ paste 1: 69 lines]` instead. `submit` swaps the tokens back before
sending; the `◆ you` card keeps the token.

Only a window of the transcript is built each frame (`Model::window`, one
60 Hz loop applying every pending event under a single write). iocraft lays
out and paints every child it is given, so the whole history made a frame
O(session) — 27 ms at 150 turns, against a 16 ms tick — and typing during a
stream lagged (1.2 s key echo at 300 messages; 30 ms after). Scrolling is
ours, not iocraft's `ScrollView` (which can only reach what was built):
`Model.anchor = (entry, rows into it)` is the first visible row, `None`
follows the tail. Two views' worth from the anchor is built and drawn from
`top: -rows`; pinned, the tail is drawn bottom-aligned. Anchoring to an
entry rather than to a row count from the bottom keeps what you are reading
still while a reply streams in below. Reaching the bottom or sending
re-pins. Raw heights use `Entry::height`; component entry replacements use
the same owner-reported geometry in measurement and rendering.

Transcript shapes, so a glance tells the kinds apart: every input and event
is a rounded card with a glyph header in its own colour (text glyphs, never
emoji): human turns `◆ you` in `AnsiValue(117)`, tool calls `⚙ name` in cyan
(described args, `✓`/`✗` result line), peer messages `⟵ name` in magenta.
Only the assistant's own words are unboxed markdown on the default
background; reasoning is dim italic. Headings render bold yellow (h1/h2
underlined) with no `#` marker. A finished tool card collapses its output
to the first line; Ctrl+O expands the most recent card to the full output
in a code fence, pretty-printed when it parses as JSON (also with a
trailing `exit code` line).

A `show` tool card is an artifact card (35 §6, added 2026-09-16): header
`▣ name · vN · <pages | lines | W×H | bytes>`, the title when it differs,
the path dim as an OSC 8 `file://` link; before `ArtifactShown` lands the
spinner row reads `writing report.pdf… 3.2 KB` from `ToolCallProgress`.
`o` opens the newest card's file with the OS (`open`/`xdg-open`); Ctrl+O
renders text kinds inline — markdown through the fence-aware path below,
code in a fence, CSV as a table; `/artifacts` is a picker over the
session's subtree (open, show inline, export).

Nothing ever looks frozen: while a turn is in flight the status line and
the transcript show a braille spinner with what is happening — `thinking…`
(waiting for the first token, as a trailing row), `preparing <tool>…` (one
row per `ToolCallPending`, the event the loop publishes on the first
argument chunk of each call), `running <tool>…` inside the card until
`ToolCallFinished`, `streaming…`/`reasoning…` while text arrives. The
16 ms frame loop runs only while `Model::animating()`.

Peer injections (`<message>`, and the pre-50 `<subagent_result>` still in
old histories) never echo raw:
`tui::model::injected` splits a `TurnStarted`/history text into one
`(peer, body)` per wrapper (inputs queued during a turn arrive as several
wrappers joined by newlines) and each becomes a `⟵ name` card, collapsed to
one line by default; Ctrl+O toggles the most recent and the body renders
through the same markdown path as assistant text. A `MessageDelivered` that
lands while the model is mid-response is inserted *above* the streaming text
(`Model::interject`), never after it: the deltas keep flowing into one
`markdown::Text`, so a table or list is not split into two half-rendered
pieces.

Assistant entries render through `markdown::Text::with(Options { width,
fence: surface::fence })` (30 §7): a closed ```` ```mermaid ```` or
```` ```json-render ```` block becomes box-drawn lines at the terminal
width; one that fails shows `╭ lang`, a dim `✗ <first error>` line and the
source; other fences and every `Card`/tool expansion keep `Text::new()`.

Subagents are sessions. `/agents` is a picker over the current session's
subtree with live state on every row (`list_agents`); Enter opens one — the
`/sessions` switch — and `/parent` climbs back. A board under the transcript
shows the live rows only: board = live, transcript = history. A child's
`Error` or cancelled `TurnFinished` interjects one line in the parent; its
results keep arriving as `⟵ name` cards (19).
With 50 (2026-09-18, verification pending) a child's result is itself a
peer exchange, `<message from="session:<child>" id="…">`, so the same card;
the picker/board `Awaiting` state comes from exact waiters and a human
answers a pending request by id (`answer_peer_request`), never by plain
steering (19 §2.3 amendment).

Rejected: `ratatui` (immediate-mode; streaming markdown + approval modals
are more code); line-oriented REPL (would be replaced immediately); an
in-app selection/clipboard (would need mouse capture and re-implement what
the terminal already does).

## 9. Config

`figment` 0.10: `<data_dir>/config.yaml` merged with `THEUTH_*` env; data dir
defaults to `~/.theuth`, with `secrets.vault` (encrypted vault: provider keys,
web keys, Slack tokens, the user's secrets — 37) and `secrets.key` (only
without a keychain), `mcp/`, `skills/`,
`knowledge/` (the OKF knowledge bundle, a git repository kept in-process by
`gix`) and `knowledge.sqlite` (its derived FTS index; delete to rebuild),
`schedules/` (one `<name>.md` per scheduled run, 34) and `schedule.sqlite`
(its run history; deleting it forgets, does not rebuild — 34 §7),
`artifacts/` (content-addressed blobs shown with `show`, 35) and
`artifacts.sqlite` (its index; deleting it orphans the blobs, swept at the
next start — 35 §3.4), `codeindex/<slug>-<hash>.sqlite` (derived tree-sitter
symbol indexes, one per repository root; delete to rebuild — 60 §4),
`models/pocket-tts/` (the Pocket TTS checkpoint and
`voices/*.safetensors` the `voice` plugin reads; `voice.model_dir` points
elsewhere — 43 §4.2), `models/parakeet-tdt/` (the Parakeet TDT ONNX
checkpoint; `voice.stt_model_dir` — 45 §4.6)
and `models/nemotron-streaming-en/` (the Nemotron streaming STT ONNX
checkpoint for live dictation; `voice.dictation_model_dir` — 54 §4.1),
`models/decision/` (laya `model.onnx`, `tokenizer.json`, `rl_agent_config.json` —
published by `release-models.sh`, fetched by the desktop model downloader like the
speech models; `decision.model_dir` — 57 §2), `models/onnxruntime/` (the one ONNX
Runtime every ONNX model above runs on: `libonnxruntime.{dylib,so}` unversioned plus
`VERSION`; published per platform by `release-models.sh`, fetched by the desktop
downloader for its own target triple; the `.app` carries its own codesigned copy in
`Contents/Frameworks`, which `models::onnx::ort_lib` prefers — 57 §6 step 2c) and
`decisions/*.jsonl` (the oracle's append-only decision log, hashes not text — 57 §2)
beside it — `10-knowledge.md`. No shared `Config` struct: each plugin
extracts its own section
(`rt.config.extract_inner::<AgentConfig>("agent")`), so `runtime` never knows
the union of all config. Layout, first run, secrets and MCP drop-in files:
`01-config-and-subagents.md` §1.
`agent.communication` (default `false`; the global communication ceiling,
50 §2.1) is agent config; `a2a.*` (`enabled: false` by default, `listen`,
`public_url`; `<data_dir>/a2a/peers.yaml` for owner-managed peer/export
bindings) belongs to the `a2a` plugin. `agent.vision_model` (52 §3; unset =
no fallback) names an exact, image-capable catalog model; a saved value that
fails that check is reported and disables only the fallback — the rest of
the `agent` section still loads. Missing keys are off; a malformed
section fails closed with a visible error.

Hot reload (v0 read everything once; added in 01 §1.4 because MCP drop-ins
are edited while `theuth` runs): `mcp/` is watched (`notify`, 300 ms debounce).
Skills (04 §1.1) and knowledge (10) resync at turn start by mtime. The
direct tool list is read once per turn (12 §4).

## 10. Workspace

```
Cargo.toml            workspace, edition 2024, resolver 3
crates/
  runtime/            library: Plugin trait, Runtime, SessionId/TurnId (≤400 lines; §4)
  platform/           library: OS primitives — process trees (pgid / Job Object), owner-only files, open-with-handler, service units, login shell + PTY program, login PATH, ORT library name, target matrix; leaf, no `runtime` (58 §3.1; step 1 2026-09-22)
  models/             library: model catalog trimmed from models.dev (added in 02)
  markdown/           library: streaming markdown renderer for the TUI (added in 03)
  oauth/              library: loopback callback, PKCE, provider token store (added in 05)
  cursor/             library: Cursor AgentService adapter behind agent::backend (added in 05 §2.5; seam 12 §6)
  acp/                library: agents.yaml, ACP registry, Harness (external harness process), renderers (06)
  tools/              plugin: registry, approval, shell (brush), fs, mcp (rmcp) (§6, 01)
  secrets/            plugin: encrypted versioned vault (provider keys included), keychain key, {{secret:NAME[:-N]}} expansion + output scrub hook, secret_* tools, masked request, --secret-* CLI (37)
  document/           plugin: Yjs documents — `yrs` authority, snapshot + update log store, derived-markdown export/import by block diff, `doc_*` wire types, headless helper client (59; step 1 2026-09-21)
  packages/documents/ TS: shared BlockNote block schema (frontmatter block) + YAML header helper, headless markdown ⇄ blocks ⇄ Yjs helper bundled into `t` and run in-process by `js-runtime` (59 §3.2, §9.2; in-process since 2026-11-21, documents-inproc-as-built-P3.md)
  knowledge/          plugin: OKF bundle, FTS index, gix history, knowledge_* tools, human concept/history search + read-at-commit (added in 10; extracted from agent in 12 §9; 49 §3.3–3.4)
  search/             library: nucleo query policy, prepared candidate text, snippets with scalar highlight ranges, SearchCategory/SearchPage envelope — no plugin, actor or store (49 §4.1)
  agent/              plugin: genai loop, session store, frame/compaction, context edits (`context.rs`), skills, subagents, repl, session search (§5, 07, 08, 26, 48, 49)
  web/                plugin: search_web / read_url, SSRF-guarded fetcher, RRF aggregator, keyless engines google/bing/brave/qwant/wikipedia/arxiv/github; one-call search reads top hits and returns relevant passages (16 §4.7)
  search-providers/   plugin: optional Firecrawl, SearXNG, OpenSERP, Brave API (`brave_api`) registered with web over the bus; only firecrawl present by default, key-gated (16); plus the `search_x` tool over xAI's `x_search`, registered while an `xai` credential exists (80)
  firecrawl-native/   library: vendored Firecrawl crawler/html heuristics (AGPL; 38)
  scrape/             plugin: scrape_url / crawl / map_site, two-tier engine, BFS crawler, `scrape` render provider (38)
  codeindex/          plugin: tree-sitter tags → sqlite symbol/reference index per repo root, workspace-aware import resolution, aider-style ranked map, code_* runtime tools (60)
  routes/             plugin: learn a site's JSON routes from the browser session; replay them over `web::Fetcher` (44)
  signal/             plugin: Signal channel and device pairing (added in 09)
  slack/              plugin: Slack channel over Socket Mode (added in 21)
  telegram/           plugin: Telegram channel over Bot API long polling (added in 98)
  computer/           plugin: screenshot + pointer/keyboard tools (27)
  surface/            library: json-render spec, jsonrepair parse, located validation, terminal rendering of json-render and Mermaid (merman), flatten for text channels, prompt block + visualize skill (30)
  wire/               library: owner event contracts, registry, generic fanout (§7)
  rpc-core-macros/     proc macro: descriptors from owner RPC traits (§7)
  rpc-core/           library: shared RPC state/identity, streams, schemas/discovery (§4, §7)
  rpc/                library: generic transport/auth, clients, engine discovery and infrastructure RPC (§7)
  rpc-compose/        library: cross-plugin RPC, startup/ACP/topic intake, unified search + SearchToolsPlugin (§7; 49 §4)
  link/               plugin: relay uplink, Noise pairing and sessions, device registry (31)
  nodes/              plugin: paired remote harnesses — control conns, dial transport for ACP children (32)
  schedule/           plugin: scheduled runs from `schedules/*.md` — tick, one session per schedule, delivery (34)
  artifact/           plugin: show tool, content-addressed artifact store + index, Typst PDF compile and page render, SVG rasterise, prompt block + pdf skill, occurrence search over saved bytes (35, 49 §3.2)
  app/                plugin: `app` tool (OpenUI Lang source → `Kind::App` artifact via the helper subprocess), `Apps` actor (`get_app`/`app_call_tool`/`app_call_status`/`app_close`, one-press consent, admission, durable pressed invocations), `AppCallChanged`, bundled `apps` skill (46)
  packages/apps/      TS: curated OpenUI library + compatibility hash, `check`, helper (`bun build --compile`), patched renderer adapter shared with desktop (46 §4, §6.2, §7)
  update/             plugin: silent self-update of the `theuth` binary — manifest GET, minisign verify, atomic rename; `--update` (added in 39)
  voice/              plugin: read replies aloud — Pocket TTS via `ptts`, `markdown::spoken`, Opus packets as `SpeechAudio` events (43); live dictation (Nemotron streaming) into the composer (54)
  talk/               plugin: a live, interruptible spoken conversation with one session — turn policy, barge-in classifier, heard-prefix ledger over `voice`'s devices and models; speech/dictation/`talk_*` RPC, `TalkEvent` (76; contract 2026-09-28)
  decision/           plugin: local typed-probability oracle (laya via ONNX Runtime) with selective gate; consumers `meeting`, `browser`, `agent` (readability) (57; step 1 skeleton 2026-09-21)
  dreaming/           plugin: the nightly own-context routine — bundled `dreaming` skill/sensor/routine, `Signals` + `Night` actors, day ledger, cases, learned-sidecar edits behind a replay gate, journal, per-night undo, `dreaming.*` RPC; `t dreaming dry-run` (136; built 2026-10-08)
  autoresearch/       plugin: measured experiment loops — study spec + draft card, noise gate, evaluator custody, git ratchet in an engine-managed worktree, brief-as-memory, reviewer, finalize into changesets, `autoresearch.*` RPC (140; built 2026-10-08)
  relay/              bin: theuth-relay, stateless encrypted-frame relay (31)
  tui/                plugin: iocraft frontend (§8)
  a2a/                plugin: A2A network boundary — official Rust SDK client/server, loopback listener gated by `a2a.enabled` and the global communication switch, `peers.yaml` bindings, `/a2a` status/reload (50 §6; implemented 2026-09-18, verification pending)
  desktop/            app: Tauri menubar frontend, client of the composed RPC surface — not a plugin (designed in 25)
  theuth/                bin: config load, plugin list from CLI flags, run (§2); service.rs: --install-service / --uninstall-service (32 §5.1)
docs/design/          this file and per-plugin decisions
```

v0 named six crates (`runtime`, `agent`, `oauth`, `tools`, `rpc`, `tui`) plus
the `theuth` bin; the rest were added by the docs named beside them, each as the kind
(plugin or library) that doc argued for. `rpc_compose::RpcPlugin` starts the
listener with `--serve`, `--headless` or implicit loopback service.
Budget: `runtime` ≤ 400 lines. `agent` is the loop and what
the loop must own (store, frame, compact, repl); frontends do not grow it.
New subsystems earn a plugin. `agent/src/lib.rs` re-exports; command structs
live next to the handler that answers them (12 §8). The wire dependency
direction is `runtime ← wire ← rpc-core ← owners` and
`{runtime, rpc-core} ← rpc`, with `rpc-core-macros` beside core; composition
depends on owners, never the reverse. The main merge list sits above both.
Owner contracts still connect plugins where behavior requires them:
`tools ← decision ← {meeting, browser}`, and `tools ← codeindex`;
secrets expansion/redaction stays in `tools`, with vault state in `secrets`.
`search-providers` also uses the `oauth` library (80 §9).
Update/settings methods stay in `update`; speech/dictation methods stay in
`talk`, and their events are declared at the producing owner.
`signal` imports `link::qr`; `nodes` uses link identity/record codecs.
`rpc-compose` supplies link dispatch during startup, not neutral `rpc`.
`artifact` still uses agent session lifecycle/search contracts (35, 49);
the pure `search` library keeps query policy independent of plugin state.
`rpc_compose::SearchToolsPlugin` is
listed in both agent-bearing plugin vectors of `theuth` independently of
`RpcPlugin`, so the `search` tool exists in plain TUI, `--print` and `--acp`
runs without the listener, 49 §4.4;
`scrape → {firecrawl-native, web, browser}` and `browser → web`, so there is
no cycle; scrape progress is a web-owned wire topic consumed by its TUI
component, not an extra dependency in neutral `rpc`. `a2a` keeps its listener,
clients and `peers.yaml`; `agent` owns intake, exchanges and task rows (50 §4).
`models` owns the
process-wide ONNX Runtime initialiser `models::onnx::ort_lib` and `voice`,
`meeting`, `decision` depend on it for that, 57 §6 step 1; `decision` depends on
`runtime`, `tools`, `models` and never on `agent` — beat: a router inside `agent`
(god-wiring, §1.4) and a model-family crate name (branding, §1.1), 57 §10).

`document` (59, added 2026-09-21) depends on `runtime` only in step 1 (its
tools arrive in step 2, when it gains `tools`); `knowledge` depends on
`document` (import hooks after `put`/`write`/`restore`/`sync`, delete), so the
chain still places document contracts below knowledge consumers; owner RPC
modules and `rpc-compose`, not neutral `rpc`, import document wire types.

`platform` (58, step 1 2026-09-22) sits beside `runtime` at the bottom:
`tools`, `secrets`, `link`, `rpc-compose`, `oauth`, `tui`, `schedule`, `update`,
`computer`, `models`, `agent`, `relay`, `desktop` and `theuth` call it for
what the OS provides; it depends on no workspace crate. `meeting` is a
`[target.'cfg(target_os = "macos")']` dependency of `theuth` (58 §3.2).

`app` (46, added 2026-09-18) depends on `artifact` (typed `Commit` with
`expected_base`, invocation rows), `tools` (`AppInvoke`, `DescribeTools`,
`ToolInspection.identity`), `rpc-core` (`RpcPeer`, the connection a view is bound
to), `agent` (`AgentEvent::SessionDeleted`, subscribed) and `runtime`.
Its own RPC modules expose app operations and its event declaration exposes
`AppCallChanged`; `agent`, `artifact` and `tools` do not import it.
`web` gained `http_request` (46 §5). Neither agent
nor artifact carries app types: the sidecar is opaque bytes to `artifact`,
and the only central additions are `tools::AppInvoke` and
`Tool::CONSUMES_SECRETS` (§4). There is no app-specific Python callable
registry, replay file or Rust evaluator.

Workspace dependencies (versions verified 2026-09-09 via `cargo info`):

| Crate | Version | Role |
|---|---|---|
| tokio | 1.53 | runtime |
| kameo / kameo_actors | 0.22 / 0.8 | bus, actors, supervision |
| genai | 0.7.0-beta.23 → 0.7 (patched, 23 §5: `ToolResponse.images`) | LLM |
| brush-core / brush-builtins | 0.5 / 0.2 | shell (core has no builtins) |
| rmcp | 3.2 | MCP client |
| sqlx (sqlite, runtime-tokio, migrate) | 0.9 | session store |
| jsonrpsee (server, macros) | 0.26 | RPC |
| iocraft | 0.9 | TUI |
| schemars | 1.2 | tool schemas and owner RPC/event discovery |
| serde / serde_json | 1 | wire |
| figment (yaml, env) | 0.10 | config |
| ts-rs | 12 | remaining owner derives (feature-gated), not the RPC client pipeline |
| gray_matter | 0.3 | skill front matter (phase 2) |
| tracing / tracing-subscriber | 0.1 / 0.3 | logs |
| anyhow / thiserror | 1 / 2 | errors |
| clap | 4 | CLI |
| agent-client-protocol | 2.1 (pinned) | ACP client + agent (acp, agent, rpc) |
| html-to-markdown-rs | 3.12 | HTML → markdown/text (web) |
| kuchikiki | 0.8 | HTML DOM for the vendored Firecrawl heuristics (firecrawl-native; 38) |
| psl | 2.1 | public-suffix list: registrable-domain checks in link filtering (firecrawl-native; 38) |
| roxmltree | 0.20 | sitemap `urlset` / `sitemapindex` parsing (firecrawl-native; 38) |
| texting_robots | 0.2 | robots.txt: disallows, `Crawl-delay`, `Sitemap:` (firecrawl-native; 38) |
| flate2 | 1 | gzip sitemaps inflated in the web fetcher (38); CLI update tarballs (39) |
| slack-morphism | upstream Git rev e2a4b014 (PR #388 merged, unreleased; 21 §2.1) | Slack Socket Mode + Web API |
| tgbot | =0.48.1 (crates.io, exact: ZeroVer; 98 §2.2) | Telegram Bot API client |
| portable-pty | 0.9 | pty open/spawn/read/write for PTY jobs (22) |
| vt100 | 0.16 | rendered screen of a PTY job (22) |
| obscura-mcp | git v0.2.2 + 2 (fork, 23 §3.3, 44 §3.1) | embedded headless browser: per-session isolates, agent tool layer (stealth + render), network capture |
| taffy / cosmic-text | obscura's vendored copies via `[patch]` (23 §2) | render layer |
| btls-sys | 0.5.6 (fork, 23 §9) | wreq's BoringSSL: `links = "btls"` + symbol prefixing on macOS so it coexists with libsignal's boring-sys |
| xcap | 0.9 (no default features) | display enumeration; capture off-macOS (27) |
| enigo | 0.6 | mouse/keyboard simulation (27) |
| image | 0.25 (png) | resize + PNG for screenshots (27; ends 13 §0.4's avoidance) |
| snow | 0.10 | Noise `IKpsk2`/`IK` on the harness side (31) |
| tokio-tungstenite | 0.30 | relay uplink WebSocket client (31) |
| axum / axum-server | 0.8 / 0.8 | `theuth-relay` HTTP + WebSocket, `--tls` (31) |
| tower-http | 0.6 | relay: static UI bundle, CSP header (31) |
| dashmap | 6 | relay: harness id → uplink table (31) |
| rand | 0.9 | pairing secrets, relay cookie secret (31) |
| croner | 4 (chrono) | cron parsing, next occurrence in a chrono TimeZone, describe() (34) |
| humantime | 2 | `every:` durations (34) |
| typst-as-lib | 0.16 (Typst 0.15; API unstable, pinned) | PDF compile: engine builder, static resolvers for the vendored `cmarker` package, located diagnostics (35) |
| typst / typst-pdf / typst-render / typst-kit | 0.15 (kit: embedded-fonts, scan-fonts) | PDF compile + page render, embedded and system fonts (35) |
| resvg | 0.47 (already transitive via typst) | SVG raster (35) |
| csv | 1.4 | CSV parse (35) |
| keyring | 3 | vault key in the OS keychain (37) |
| chacha20poly1305 | 0.10 | vault encryption (37; already transitive via snow) |
| zeroize | 1 | secret values in memory (37) |
| aho-corasick | 1 | one-pass output scrub (37; already transitive via regex) |
| rpassword | 7 | --secret-set without echo (37) |
| semver | 1 | update version rule `remote > current ∧ same major` (39; already transitive) |
| minisign-verify | 0.2 | update payload signatures, the updater plugin's own verifier (39) |
| tar | 0.4 | extract the one-file CLI update tarball (39) |
| tauri-plugin-updater | 2 | desktop: check + download at tick, install at quit (39; desktop only) |
| ptts | 0.2 (git-pinned until 0.2.4 publishes `synth`) | Pocket TTS inference on CPU via `xn`, streaming, drop-to-cancel (43) |
| opus | 0.3 | libopus encoder: 80 ms packets at 32 kbps for `SpeechAudio` (43; needs `CMAKE_POLICY_VERSION_MINIMUM=3.5`, set in `.cargo/config.toml`) |
| parakeet-rs | 0.3 (`load-dynamic`: `libonnxruntime` found at run time beside the checkpoint) | Parakeet TDT speech-to-text for voice notes (45; static ORT clashes with sentencepiece's protobuf) |
| symphonia | 0.5 (aac, isomp4, mp3, ogg, wav, mkv) | demux/decode inbound voice notes; Opus packets go to `opus` (45) |
| rubato | 0.16 | resample voice notes to 16 kHz (45) |
| mp3lame-encoder | 0.2 | MP3 clips for Signal and Slack voice replies (45) |
| wiremock | 0.6 dev | provider contract tests |

Build prerequisites (23 §9): `cmake`, `clang`/`libclang` and `llvm-objcopy`/`llvm-nm` (brew `llvm`) for BoringSSL
(obscura's stealth TLS); network on the first build for the prebuilt V8
archive (`RUSTY_V8_ARCHIVE` for offline). `panic = "unwind"` stays: obscura's
`catch_unwind` around DOM ops needs it.

Lints: `missing_docs = warn`, `clippy::all = warn` while the crates are being
built out in parallel; flips to `deny` once phase 3 lands and the workspace is
clippy-clean.

## 11. Spike results (2026-09-09)

All six ran green as throwaway `spikes/examples/*.rs`, then were deleted.
Facts that changed a decision are already folded into the sections above;
this is the residue that phase 1 needs.

1. **kameo registry** — yes, default features. `ActorRef::register(&self,
   name) -> Result<(), RegistryError>` and `ActorRef::<A>::lookup(name) ->
   Result<Option<ActorRef<A>>, RegistryError>`, both sync. Stores concrete
   `ActorRef<A>` only (no `Recipient<M>` registration), so plugins share
   actor types for commands. Fallback `HashMap` not needed.
2. **MessageBus bounds** — `Publish<M>: M: Clone + Send + 'static`;
   `Register<M>: M: Send + 'static`. Routing key is `TypeId` only.
   Measured 10 publishes × 2 subscribers = 20 clones. `BestEffort` with a
   bounded(2) slow subscriber delivered 3/10, silently. `Guaranteed` stalled
   the bus actor 1.4 s. Dead subscribers auto-unregister only on
   `ActorNotRunning`. `Unregister<M>::new(actor_id)` takes the id.
3. **brush** — see §6. Extra: `Shell::builder().build()` is async;
   `ExecutionExitCode` has no `Display`/`Debug`, use `u8::from`; macOS `cd
   /tmp` reports `/tmp` (logical cwd). AST types re-exported at
   `brush_core::parser::ast`.
4. **genai 0.7.0-beta.23 vs Anthropic** (`claude-sonnet-4-5` resolves with no
   namespace) — streaming works end to end. Must set
   `ChatOptions::with_capture_tool_calls(true).with_capture_usage(true).with_capture_content(true)`
   or `StreamEnd` carries `None`. `ToolCallChunk.fn_arguments` is
   `Value::String(cumulative partial JSON)`, not a delta and not parsed; parsed
   args come only from `StreamEnd::captured_tool_calls()`. `ChatStreamEvent`
   has undocumented `Heartbeat` and `ThoughtSignatureChunk` variants — match
   exhaustively. Round trip: `end.into_assistant_message_for_tool_use()`
   returns `Option<ChatMessage>` (keeps Anthropic signed-thinking blocks) +
   `ChatMessage::from(ToolResponse::new(call_id, text))`. `StopReason` seen:
   `ToolCall("tool_use")`, `Completed("end_turn")`; compare with `matches!`.
   Observed sequence: `Start, ToolCallChunk×5 (Heartbeat interleaved), End`.
5. **iocraft under tokio** — yes; `use_future` is polled inside `render_loop`
   on whatever executor awaits it, no smol. Pattern: own the
   `mpsc::Receiver` in `ContextProvider(value: Context::owned(..))`, `take()`
   it via `use_context_mut` into `use_future`, drive `State<T>`. Hooks are
   render-only, so the future cannot call `SystemContext::exit()`; flip a
   `State<bool>` and call `exit()` in the next render. Non-TTY stdout does not
   panic but concatenates frames — guard with `stdout().is_terminal()` and
   use a plain printer otherwise.
6. **jsonrpsee 0.26 fan-out** — `#[rpc(server, client)]` with
   `#[subscription(name, unsubscribe, item = Value)]`; server fn receives
   `PendingSubscriptionSink`, `accept().await?`, then one `tokio::spawn` per
   subscription owning a `broadcast::Receiver` taken *before* accept. Loop
   must `select!` on `sink.closed()` or an idle bus parks the task forever;
   `Lagged(n)` is the only lag signal (publisher never blocks). 3 clients × 20
   events, publisher ≈ pure sleep time; request on the subscribed connection
   mid-stream works. `pipe_from_stream` no longer exists.

Resolved follow-up from spike 3: `ExecutionParameters::process_group_policy`
is public and `NewProcessGroup` puts each external command in its own group
(`commands.rs:611`, pgid = child pid at `:640`), but nothing returns that pgid
to the embedder and `ShellExtensions` has no spawn hook. **First patch:**
fork brush-core, add `ExecutionParameters::on_spawn: Option<Arc<dyn Fn(pid,
pgid) + Send + Sync>>` (or record `last_spawned_pgid` on `Shell`), consume via
`[patch.crates-io] brush-core = { git = "<fork>", rev = ".." }`, PR upstream.
The shell tool `killpg`s that group on timeout.

## 12. Phases

Each phase ends with a runnable check, not a test suite.

| Phase | Deliverable | Check | Status (2026-09-11) |
|---|---|---|---|
| 0 | workspace, `runtime`, `theuth` starts an empty plugin list | `t --version` | done |
| 1 | agent + tui: streamed chat, sessions persisted and resumable | chat, quit, `t --resume <id>` shows history | done; verified in a real pty |
| 1 | tools: shell via brush + fs, approval gate in tui | ask model to `ls`; approval modal; output returned | done; orphan kill verified (`sleep 30` group dead after timeout) |
| 1 | mcp: one configured stdio server's tools callable | `@modelcontextprotocol/server-everything` `echo` | done (`everything__echo` → `Echo: hi`; registered as plain `echo` since 01 §1.4) |
| 2 | rpc plugin, `--serve`; ts-rs bindings emitted | subscribe + send_input round trip over WS | done; headless e2e: shell + write/read + list/load sessions + shutdown, all over the wire |
| 2 | skills | skill body appears in prompt on load | done (`docs/skills.md`) |
| 3 | subagents, steering polish | parent receives child result as tool output | superseded by 01 §2 (detached) |
| 4 | desktop app over rpc (25) | 25 §9 steps 1–9 | done 2026-09-15 (chat/settings/knowledge smoked in the webview; 50 streaming sessions at 59.9 fps, 0 long tasks; `.app` launched under launchd's env, daemon inherited `~/.zshrc`; bundle/signing not exercised; 25 §12) |
| 5 | course correction (12) | docs and tree agree | done 2026-09-11 (12 §8 lib.rs re-exports stays opportunistic) |
| 6 | steering ids + undo/redo | 01 §2.3, 07 §8.8 | done 2026-09-11 |
| 7 | snap compaction (13) | `/compact snap` on a vision model; a fact only in the archive is recalled | done 2026-09-11 (4 frames, 10/10 offsets recalled without tools; ~4.5k tokens/frame measured) |
| 8 | background jobs (14) | `shell` returns within grace; `<job_result>` starts a turn; no orphans at shutdown | done 2026-09-11 (stub → wake turn, mid-turn inject, inline once, `sleep 300` dead after shutdown) |
| 9 | ACP (06): external harnesses as subagents, `t --acp` | opencode child streams, approval relayed, result delivered, resume via session/load; stdio client runs prompt/deny/cancel/load | done 2026-09-12 |
| 10 | server configuration (15): owners, per-user sandboxed workers (Landlock/Seatbelt), postgres later | — | shelved 2026-09-12; preconditions in 15 §9 |
| 11 | web (16): `search_web`/`read_url` plugin + `search-providers` plugin (Firecrawl, SearXNG, OpenSERP, Brave) | keyless search merges engines with SERP features; SSRF matrix rejects; rendered fetch via a provider | done 2026-09-12 (search_web merges duckduckgo+wikipedia with a knowledge panel; SSRF refusals; rendered errors without a provider; firecrawl default-on, key-gated) |
| 12 | Slack (21) | Socket Mode channel, streamed threads, approvals, subagent threads | done 2026-09-14 (21 §19) |
| 13 | PTY jobs (22) | `start` a REPL with `ready`, `send` an expression, read the answer off the screen; the harness drives its own TUI | done 2026-09-14 (3 tool calls for the REPL, `pty="true"` result; the harness read `no session · idle` off its own TUI; 22 §11) |
| 14 | browser (23) | `browser_open` reads HN; a screenshot of a local dev server is described from the image; `read_url rendered` keyless | done 2026-09-14 (one `browser_open` names the top story; colours of a fixture page read off the screenshot, not the text; `read_url rendered: true` without Firecrawl; 23 §13) |
| 15 | message_user (24) | a bound Slack session receives a screenshot in its thread; an unbound RPC session lands in the owner DM and on the phone with the `session …` line | done 2026-09-14 (owner DM with the screenshot, three tool calls; bound thread and Signal unit-tested only; 24 §9) |
| 16 | session search (26) | `search_sessions` over a real store ranks the expected session first with a highlighted snippet; ⌘K and `/search` show it | done 2026-09-15 (26 §8); public `search_sessions` replaced by `search` in phase 29 |
| 17 | computer (27) | composite screenshot of two displays described; TextEdit typed into and verified from the PNG; a click on display 2 lands | done 2026-09-15 (screenshot + open/key/type/refusal smoked on two displays; live click aborted by the user mid-turn, mapping unit-tested only; 27 §13) |
| 18 | rewind (29): edit, regenerate, fork | 29 §9 checks 1–6 headless, 7–8 in both UIs | in progress 2026-09-15 |
| 19 | link (31): phone/browser drives the harness through a stateless relay, Noise E2E, same JSON-RPC | 31 §12 | done 2026-09-15 (relay + headless + `t --link` QR; browser paired IKpsk2, reconnected IK, no secrets in storage; device script paired/reconnected/revoked; relay restart re-registers <4 s; TUI `/link` card and badge in a pty; iOS build, camera scan and 31 §11 bench not run; 31 §13) |
| 20 | nodes (32): a harness on another machine paired to this one; `spawn_subagent` runs there over a link mode-1 conn | 32 §11 | in progress 2026-09-15 |
| 21 | schedule (34) | an `every: 20s` file fires a titled session twice; a `cron` reply lands in the owner DM; a laptop-sleep fire arrives once on wake | done 2026-09-16 (20 s cadence, restart reuse + `lost`, one-shot consumed, `busy` skip, model-made `demo-cron` via the tool; owner-DM delivery, timeout and laptop sleep not exercised; 34 §13) |
| 22 | artifacts (35) | 35 §11 checks: a `.pdf` show compiles and its page-1 image comes back to the model; the card, panel and Slack thread each show it; a phone fetches it through the relay | done 2026-09-16 (headless: md/csv/svg/pdf shown, page-1 PNG to the model, compile error located `5:16`, v2 on re-show, list/get/export over RPC; TUI card, Ctrl+O and `/artifacts` on a pty; desktop webview, Slack/Signal live and the relay not exercised; 35 §14) |
| 23 | loops (33) | a `0s` file with `until` runs until the check passes and removes itself; `schedule_done` from a run ends it; `pause`/`resume` flips the line; a run with a live child stays open; `schedule_status` reports from chat | done 2026-09-16 (all five headless; also `max_runs` cap, broken check, `removed`, restart → `lost` + resume, status from history after the file is gone; three defects found and fixed in smoke — tick wake, pending children, settle; owner-DM delivery, subtree timeout, the §2 port loop with an external harness not exercised; 33 §11) |
| 24 | secrets (37) | a `shell` echoing `{{secret:T}}` shows the placeholder in every frontend and in `messages.body`; `secret_capture` stores a token the transcript never contains; a rotated key is reachable as `:-1` and restorable; a data dir with `credentials.yaml` starts with the file imported and gone; a placeholder in `read_url` asks | done 2026-09-16 (all headless with a real model, plus the TUI on a pty; three leaks found and fixed in smoke — expanded job `command` in `JobEvent`, capture output through `JobEvent`, pty tail; keychain key store and the desktop panes not exercised; 37 §15) |
| 25 | scrape (38) + in-tree SERP (16 §3.2) | crawl a docs site scoped to its directory; `map_site` via sitemap; `search_web` keyless on google/bing/brave/qwant/duckduckgo | done 2026-09-17 (fetch tier live: docs.rs and tokio.rs crawls fill their budgets in scope, `map_site` 11 URLs with titles; SERP live: brave + duckduckgo answer, google/qwant walled, bing served decoys → `reject_decoys`; two crawl defects found and fixed in smoke — duplicate links eating the budget, nav chrome surviving `only_main_content`; headless `list_tools`/`get_prompt` checked; render tier, a real model turn and the UI on a live run not exercised; 38 §11; search_web one-call read+passages 2026-09-17, 16 §4.7) |
| 26 | update (39): `theuth` and `theuth.app` update themselves, silently; Homebrew tap; Linux CLI tarballs | 39 §12 steps 1–10 | in progress 2026-09-17 |
| 27 | triggers (40): `when:` Python sensors on `every:` files, fingerprint dedupe, `for`/`cooldown`/`mode`/`memory`/`expires`, creation-time dry run, `pr_watch.py` | 40 §9 steps 1–7 | v1 2026-09-28, unshelved: `when:` Python sensors in Monty, no relay hooks; build in progress |
| 28 | knowledge checks (41): `check:` on a concept, daily sweep, `(stale: …)` hints, `knowledge_verify`, picker/explorer run · edit · accept · fix with an agent | 41 §14 steps 1–6 | planned 2026-09-17 |
| 29 | unified search (49): sessions, artifacts, knowledge, knowledge history behind one `search` RPC and one `search` tool; `search_refresh`; exact readers `get_artifact`/`artifact_search_match`/`knowledge_read_revision` | 49 §8 | done 2026-09-18 (fixture RPC smoke 62/62; tool invoked by a real model in runtime, native child, headless, `--print` and `--acp` runs; search and reads through the encrypted link; desktop/mobile dialog approved by the user; `/search` query, chips and artifact preview on a pty; release large corpus warm p95 2.4 ms, cold first reply 1.7 ms, all groups ready 4.0 s; peak RSS, the full 8.3 TUI matrix and the packaged iOS keyboard not measured; 49 §11) |
| 30 | apps (46): `app` publishes an OpenUI screen the desktop renders progressively; a press runs its Mutation with zero approval cards; edits are CAS-atomic; TUI/Slack/Signal show source | 46 §10 | done 2026-09-18 on `feature/apps`, merge with limitation (packages/apps 78 tests, desktop 150 tests + build, `crates/app` publish→open→call→edit test; real RPC smoke 14/14 incl. mutating/destructive/secret presses with zero `ApprovalRequested`, `needs_approval` for automatic asks, duplicate/mismatched IDs, stale generation, peer close, CAS conflict; relay probe 7/7 through a real local relay with the desktop's link crypto — pair, get_app, press, status, reconnect, revoke; DOM click on the fixture panel → `Healthy`, count 1; visuals accepted by the user at the production URL; frontier steering 15/15 first pass, vehicle 19/20, small model not run; performance: dev-build trace first statement 9.2 s before commit, frame interval p95 18 ms; production cold load one 146 ms long task and frame budget uncertified — accepted limitation, not a gate; **not run**: Linux runtime, phone hardware, Developer ID/notarized clean machine (signing external), a real streaming-provider capture, `add_mcp_server`-installed backend restart; 46 §12) |
| 31 | agent communication (50): default-off global ceiling + inherited opt-out; sibling/cross-root discovery; durable exchanges with exact `reply_to`; suppression/generation revocation; `a2a` plugin over the official SDK | 50 §12.2 scenarios; 50 §12.1 library gate | implemented 2026-09-18, verification pending — code paths landed in `agent`, `tools`, `a2a`, `rpc`, frontends; no runnable check or conformance run recorded yet; not as-built until that record lands |
| 32 | vision fallback (52): `agent.vision_model` beside the title model in TUI and shared General; text-only main model asks, tool-free vision model answers, one typed `<vision_observation>` note appended; image-capable mains bypass; Python/MCP images survive as files | 52 §10 gates, request order captured at the transport seam | built 2026-09-19 on `feature/vision-fallback`; verified per 52 §11 (wiremock contract test: question → vision → main with no `tools` on the auxiliary calls, native bypass, unset notice, malformed-reply failure without in-turn retry, cancel; headless live run over RPC incl. restart persistence and invalid-selection startup; `/vision` on a pty; shared UI settings row, slash toasts, composer warning, observation card + reload, 390×844 General). User visual sign-off pending; Anthropic/Cursor/gateway transports, iOS, and live Python/MCP image ingress not exercised |
| 33 | codeindex (60) | on this repo: code_find("ToolRegistry") → registry.rs; code_refs("RegisterTool") lists knowledge/scrape/… call sites with provenance=import; code_map(budget=1500) ≤ 1725 est. tokens; code_impact("HEAD~1") names the symbols the last commit touched | step 1 2026-09-21 (crate, store, tags parse for rust/ts/tsx/js/py/go, reconcile-on-call, `code_find`/`code_outline`; 60 §19); step 2 2026-09-21 (import queries, Cargo workspace + `mod` tree, `oxc_resolver`, Python, Go resolvers, refs `provenance`/`confidence`, affected-set recompute, `code_refs`; on this repo `code_refs("RegisterTool")` → 62 sites all `import 1.0`; 60 §20); step 3 2026-09-21 (weighted personalised PageRank over the file graph, `files.rank`/`symbols.rank` persisted per reconcile in 0.15 s, `code_map` with/without `focus`, `code_symbol`, receiver-call confidence + stoplist; on this repo `code_map(budget=1500)` → 1 650 est. tokens, `runtime/src/lib.rs` and `tools/src/lib.rs` in the top 15, `focus=["ScrapeUrlTool"]` → `scrape/src/tools.rs` first; 60 §21); step 4 2026-09-21 (`code_impact` from `gix` tree/blob diffs — `A..B`, `A...B`, `R`, `WORKTREE` — hunks mapped onto the range's own parse, referencers/importers/transitive/tests; first-parent co-change walk into `cochanges` in 0.43 s for 300 commits, `code_symbol` co-change section, `codeindex_stats` RPC, `<import>` edge weight 0.1; on this repo `code_impact("176bf52")` names every `rank.rs` item + the `code_map`/`code_symbol` types with `index.rs`/`tools.rs` as referencers, `cochanges` 5 224 pairs; 60 §22) — **done 2026-09-21 (60 §19–§22)** |
| 34 | durability (109): turn journal (`turn_steps`, `tool_calls`, `questions`, `waits`, `jobs`, `pty_screens` in `sessions.sqlite`, replicated by 68), eager `ResumeTurn` at boot with safe replay (lost model call re-issued from the identical frame; read-only calls re-run, mutating calls reported as interrupted with effect unknown), jobs journaled for `lost` reporting and leak reaping, durable approvals/asks/waits, ACP `session/load` + delta handoff, drain on graceful stop | 109 §11: crash-injection matrix (`THEUTH_CRASH_AT`), job reaper and PTY snapshot tests, manual `kill -9` smoke | planned 2026-10-06 — design v0, waves W1–W6 not started |

Known gaps carried forward: cancel/error paths in the loop are code-reviewed,
not smoke-tested; the `Jobs` actor kills every process group on shutdown
(14 §2); a `setsid` child still escapes; no upstream PR yet for the
brush `on_spawn` patch; RPC token compare is plain `==` (loopback only);
session actors are never evicted from the supervisor; `cargo test -p
knowledge` hung once (2026-09-11, 0% CPU, parallel threads; 1/7 runs), not
reproduced - run with `--test-threads=1` if it recurs and bisect gix vs sqlite.
The same hang reproduces in `cargo test -p agent --lib` on `main` (2026-09-19,
1/6 runs, also 1/4 on the vision branch): ~15 sqlite-backed tests park on
SQLite's unix VFS mutex in `sqlite3LeaveMutexAndCloseZombie` while other
`Store::open`s fail with `pool timed out while waiting for an open
connection`; it is sqlx/sqlite teardown under parallel test threads, not any
one test. `--test-threads=1` is the workaround.
ACP: binary registry installs and terminal-type login messages are not
smoke-tested; ACP children cannot message their parent (no MCP back-channel,
06 §3.8). web: hosted providers (Firecrawl, Brave API, SearXNG, OpenSERP)
verified only against documented response shapes, not live; keyless SERP
engines: bing/brave parsers driven by captured 2026-09-17 fixtures,
google/qwant blocked from the capture network (inline happy-path fixtures,
captured `Blocked` fixtures; 16 §10).

## 13. Lessons carried from jarvis (design only, no code)

- One WebSocket API with token auth, localhost bind: keep.
- SQLite WAL, data dir owns state/logs/token: keep.
- Per-subsystem crates depending only on a core crate: keep the shape, cap
  the core (§1.5).
- `Event` enum on `tokio::broadcast`: replaced by type-routed `MessageBus`.
- Subsystems that were never used daily (meetings, signal, slack, voice,
  goals, loops, notes, okf, character, continuity): not in v0. They return
  as plugins when a doc argues the need, and only as plugins. Returned so far:

  | Was | Now | As | Doc |
  |---|---|---|---|
  | signal | `signal` crate: channel + pairing | plugin | 09 (in-agent module rejected: only plugins may return) |
  | slack | `slack` crate: Socket Mode channel, streamed threads, approvals, subagent threads | plugin | 21 |
  | telegram | `telegram` crate: Bot API long polling, drafts + rich messages, topics as threads, inline-keyboard approvals | plugin | 98 |
  | okf | `knowledge` crate: store, FTS index, gix history, `knowledge_*` tools | plugin | 10, 12 §9 (the harvest *model call* stays in `agent`: it is a continuation of the live frame, 07; keep-it-all-in-agent rejected by the user) |
  | control | `computer` crate | plugin | 27 (safety engine not ported: `Risk` covers it) |
  | scheduler | `schedule` crate: files, tick, one session per schedule, `Deliver` | plugin | 34 (heartbeat, goals briefings, task DAG, notify flags, phase plumbing not ported: each is a file the user writes or a primitive the harness already has) |
  | updater (Tauri shell only, 966 lines) | `update` crate: manifest, minisign, atomic rename over `current_exe()`; the `.app` via `tauri-plugin-updater` at quit | plugin | 39 (toast, modal, snooze, phases, relaunch, daemon hunting not ported: silent by construction) |
  | voice | `voice` crate: Pocket TTS in process (`ptts`), one Opus packet per bus event, `speak`/`stop_speaking`/`voice_status`; Parakeet TDT speech-to-text (`parakeet-rs`), `[voice note, N s]` inputs and MP3 voice replies per prose block on Signal and Slack | plugin | 43, 45 (system-voice fallback, per-message audio cache and TUI playback not ported) |
  | programs (bespoke sandboxed app programs, Monty callables) | `app` crate + OpenUI Lang: UI source as an artifact, Query/Mutation bound to ordinary native/MCP tools, one press = one approval | plugin | 46 (program registry, replay cells, second approval card and no-egress sandbox not ported: the design rejects them) |
