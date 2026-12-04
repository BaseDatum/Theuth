# 232 — Environments: toggleable, composable access bundles per session

Status: contract · 2026-12-03 · owner decisions locked · not built. Extends `219-always-ask.md` (mandatory human approval overrides), `37-secrets.md` / `221-external-secrets.md` (secret placeholders and scrubbing), and `67` / `185` (`replica::files::mirror_at` mesh sync).

## 1. Summary & Motivation

An **environment** is a named, mesh-replicated bundle of access—env vars, secret references, generated config files, filesystem grants, network rules, MCP servers, and approval/guard policy—that a user toggles on or off per chat session.

Today, giving an agent access to a customer's cloud footprint (e.g., four AWS accounts and five EKS clusters) means either exposing the user's whole workstation environment to every session or hand-wiring ad-hoc `env` flags and `always_ask` rules per chat. Environments separate *defining* scoped access from *activating* it:
- **Bare sessions** (no active environment) behave identically to today.
- **Agents compose** environments using discovery knowledge in a skill (`skills/environments.md`) and submit them as drafts; **only a human** approves a draft or activates an environment on a session.
- **Opt-in containment (`guard: sandboxed`)** compiles the environment's path and host rules into OS-level sandboxing (`nono`) plus an in-daemon filtering proxy, without rewriting the agent loop.

```mermaid
flowchart LR
  subgraph compose["Compose (human-gated)"]
    skill["skills/environments.md"] --> agent["Agent: env_put / env_test / env_draft"]
    agent --> card["Chat EnvDraftCard → Human Approve"]
    card --> yaml["<data_dir>/environments/<name>.yaml<br/>(replica::files::mirror_at)"]
  end
  subgraph runtime["Session Activation"]
    yaml --> toggle["Human toggle / env_request Allow"]
    toggle --> mat["materialize() → <runtime>/env/<session>/"]
    mat --> reg["ToolRegistry: AlwaysAskWhy::Environment + MCP unhide"]
    mat --> host["Host tier: shell / PTY / MCP / ACP env overlay"]
    mat --> guard["Guard tier (SpawnWrap): t guard-exec (nono) + session proxy"]
  end
```

## 2. Decisions (locked)

- **D1 — Six composable primitives + policy.** Any number of each primitive in one environment (e.g., 4 AWS accounts + 5 EKS clusters together): `var`, `secret`, `file`, `path`, `host`, `mcp`, plus `policy` (`rules`, `guard`, `auto_off`, `inherit_to_subagents`).
- **D2 — Bare sessions unchanged; restriction is opt-in.** A session with zero active environments has no overlay, no extra approvals, and no sandbox. `guard: off` applies overlay + policy only; `guard: sandboxed` adds OS confinement + network proxy.
- **D3 — Agents compose; no hard-coded discovery code.** Provider/CLI discovery lives in `skills/environments.md`. Rust provides six tools (`env_list`, `env_get`, `env_put`, `env_draft`, `env_test`, `env_request`). Writes always land as `draft`; approve and activate are human-only (219 §2.4 press rule).
- **D4 — File-backed, mesh-replicated YAML.** One file per environment at `<data_dir>/environments/<name>.yaml`, mirrored via `replica::files::mirror_at` (`crates/replica/src/lib.rs#L97-L124`, `crates/replica/src/files.rs#L100-L120`). Stores only secret placeholders (`{{secret:…}}`), never plaintext values.
- **D5 — Deterministic wildcard grammar + `explain()`.** Host and path matching share one pure evaluator in `crates/environments` exposing `explain(env, target) -> ExplainResult`, used identically by `env_test`, the guard proxy, and the UI "Effective access" tab.
- **D6 — Session state in SQLite.** `sessions.environments TEXT NULL` (JSON array of names), migration `0083_session_environments.sql`, `SESSIONS_WIRE_SCHEMA` bumped `80 -> 83`. Subagents inherit an env only when `policy.inherit_to_subagents: true`.
- **D7 — Materialize across all execution surfaces.** Per-session dir `<runtime>/env/<session>/`; env overlay applied to `shell`, `start`/PTY, env-bound MCP stdio spawns, and ACP harnesses; expanded secrets registered with the vault scrubber (`Vault::remember_external`, `crates/secrets/src/vault.rs#L1156`, `#L1599-L1645`).
- **D8 — Policy via 219 choke point (per-call scoped; updated 2026-12-04).** `AlwaysAskWhy::Environment { name, envs }` plugs into `ToolRegistry::effective()` (`crates/tools/src/registry.rs`)—works even with approvals off, never answered by the double, denies when owner is absent—and applies **per call** ONLY to calls attributed to an active environment (see §26). Calls that use no environment follow only the session's normal approval settings.
- **D9 — Guard mode uses `nono` 0.82 via trampoline + in-daemon proxy.** `Sandbox::apply_auto` runs only inside `t guard-exec` (never the daemon). Guarded `shell()` runs per-call via the trampoline instead of in-process `brush`. macOS + Linux supported; Windows fails closed.
- **D10 — UI placement.** No sidebar item. Lives in Settings → Security → `environments` (`/settings/environments/$name`, registered in `availableViews()` for `show_view`), Composer `+` menu sheet, chips above composer with `auto_off` countdown, chat `EnvDraftCard`, and `ApprovalCard` environment band.
- **D11 — Naming.** `environment` / `environments` is unused in the codebase (`aws-profiles`, `webprofile`, `context`, `workspace` are taken). Environment names match `^[a-z0-9][a-z0-9-]{0,47}$`.

## 3. Data Model & Storage

Files live at `<data_dir>/environments/<name>.yaml` and replicate across the mesh via `replica::files::mirror_at(data_dir.join("environments.sqlite"), data_dir.join("environments"), "environment_files", Duration::from_secs(30), None)`. Hand edits propagate via the mirror's 300 ms watcher; external edits to an `approved` file that add primitives or weaken `policy` downgrade `status` to `draft` on load unless signed/written by an approved RPC (v1: hand edits on disk keep `status` as written—documented residual in §11).

### Complete YAML example (4 AWS accounts + 5 EKS clusters + host wildcards)

```yaml
name: acme-prod
title: Acme Production
color: orange               # neutral | blue | green | orange | red | purple
status: approved            # draft | approved
created_by: agent:session-0196b4e2  # or "human"
primitives:
  # Plain env vars
  - kind: var
    key: AWS_SDK_LOAD_CONFIG
    value: "1"
  - kind: var
    key: ACME_ENV
    value: prod
  # Secret refs (never raw values; expanded at materialize time + scrubbed)
  - kind: secret
    key: AWS_SHARED_CREDENTIALS_TOKEN_LEGACY
    ref: "{{secret:aws/corp/acme-legacy-token}}"
  - kind: secret
    key: DATADOG_API_KEY
    ref: "{{secret:bw/ops/dd-prod-uuid#api_key}}"
  # Generated config files in <runtime>/env/<session>/ (mode 0600)
  - kind: file
    filename: aws-config
    env: AWS_CONFIG_FILE
    content: |
      [profile acme-core]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 111111111111
      sso_role_name = ReadOnlyOps
      region = us-east-1
      [profile acme-payments]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 222222222222
      sso_role_name = ReadOnlyOps
      region = us-east-1
      [profile acme-data]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 333333333333
      sso_role_name = ReadOnlyOps
      region = us-west-2
      [profile acme-edge]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 444444444444
      sso_role_name = ReadOnlyOps
      region = eu-west-1
  - kind: file
    filename: kubeconfig
    env: KUBECONFIG
    content: |
      apiVersion: v1
      kind: Config
      current-context: eks-core-us-east-1
      clusters:
        - { name: eks-core-us-east-1,     cluster: { server: https://core.eks.acme.internal } }
        - { name: eks-payments-us-east-1, cluster: { server: https://pay.eks.acme.internal } }
        - { name: eks-data-us-west-2,     cluster: { server: https://data.eks.acme.internal } }
        - { name: eks-edge-eu-west-1,     cluster: { server: https://edge.eks.acme.internal } }
        - { name: eks-ml-us-east-1,       cluster: { server: https://ml.eks.acme.internal } }
      contexts:
        - { name: eks-core-us-east-1,     context: { cluster: eks-core-us-east-1, user: acme-oidc } }
        - { name: eks-payments-us-east-1, context: { cluster: eks-payments-us-east-1, user: acme-oidc } }
        - { name: eks-data-us-west-2,     context: { cluster: eks-data-us-west-2, user: acme-oidc } }
        - { name: eks-edge-eu-west-1,     context: { cluster: eks-edge-eu-west-1, user: acme-oidc } }
        - { name: eks-ml-us-east-1,       context: { cluster: eks-ml-us-east-1, user: acme-oidc } }
      users:
        - name: acme-oidc
          user: { token: "{{secret:acme-eks-bearer}}" }
  # Filesystem grants (enforced in guard: sandboxed)
  - kind: path
    glob: "~/.aws/sso/cache/**"
    access: read
  - kind: path
    glob: "~/work/acme-infra/**"
    access: readwrite
  # Network rules (enforced by session proxy in guard: sandboxed)
  - kind: host
    rule: "*.amazonaws.com:443"
  - kind: host
    rule: "*.eks.acme.internal:443"
  - kind: host
    rule: "a.*.datadoghq.com:443"
  - kind: host
    rule: "10.40.0.0/16"
  - kind: host
    rule: "!sts.gov-east-1.amazonaws.com"
  # MCP servers enabled by this environment
  - kind: mcp
    server: kubernetes
    env:
      KUBECONFIG: "{{env_file:kubeconfig}}"
  - kind: mcp
    server: datadog
    env:
      DD_API_KEY: "{{secret:bw/ops/dd-prod-uuid#api_key}}"
policy:
  rules: ask_all              # normal | ask_writes | ask_all | read_only
  guard: sandboxed            # off | sandboxed (vm reserved, rejected in v1)
  auto_off: 30m               # humantime duration (e.g. 15m, 2h) or null
  inherit_to_subagents: false
checks:
  ran_at: "2026-12-03T09:42:10Z"
  passed: true
  items:
    - kind: command
      target: "aws sts get-caller-identity --profile acme-core"
      ok: true
      detail: "exit 0 (account 111111111111)"
    - kind: deny_path
      target: "~/.ssh/id_ed25519"
      ok: true
      detail: "denied (default deny)"
    - kind: deny_host
      target: "169.254.169.254:80"
      ok: true
      detail: "denied (implicit private/metadata deny)"
```

`{{env_file:<filename>}}` inside `mcp.env` or `var.value` resolves to the materialized path `<runtime>/env/<session>/<filename>`.

## 4. Wildcard Grammar & `explain()`

### Host rules (`primitive.kind == host`)

| Pattern | Matches | Does NOT match | Notes |
|---|---|---|---|
| `*` | Any public hostname on any port | Private/link-local/loopback/metadata IPs | Public-only wildcard |
| `*.example.com` | `a.example.com`, `a.b.c.example.com` | `example.com` (apex), `evil-example.com` | Any subdomain depth ≥ 1 |
| `a.*.example.com` | `a.foo.example.com` | `a.foo.bar.example.com`, `a.example.com` | Mid-label `*` = **exactly one** DNS label |
| `host:port` / `*.ex.com:443` | Exact port (e.g. `443`) | Other ports | Omitting `:port` matches any port |
| `10.40.0.0/16` (CIDR) | Any IPv4/IPv6 in prefix (optional `:port` via `[fd00::/8]:443` or `10.40.0.0/16:443`) | Outside prefix | Explicitly opts in a private range |
| `!<rule>` | Negation of any pattern above | — | **Deny always beats allow** |

**Implicit private/metadata deny:** `127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16` (including `169.254.169.254`), `0.0.0.0/8`, `::1/128`, `fc00::/7`, `fe80::/10`, `localhost`, and `*.localhost` are **always denied** unless explicitly matched by a positive CIDR or exact host rule (never by `*` or `*.internal` resolving to a private IP—the proxy validates resolved IPs after DNS lookup).

**Evaluation order for hosts:**
1. Any `!rule` matching the target host/port (or resolved IP) → **Deny** (`matched_rule: Some("!…")`).
2. Target is private/link-local/loopback/metadata → **Allow** only if an explicit positive CIDR or exact host/IP rule matches; else **Deny** (`reason: "implicit private/metadata deny"`).
3. Any positive host/wildcard/CIDR rule matches → **Allow** (`matched_rule: Some(rule)`).
4. Otherwise → **Deny** (`reason: "default deny"`).

### Path rules (`primitive.kind == path`)

| Pattern | Matches | Notes |
|---|---|---|
| `~` / `~/foo` | Current user's `$HOME` / `$HOME/foo` | Expanded before matching; relative globs rejected at validation |
| `*` | One path segment (does not cross `/`) | Same semantics as `globset` `literal_separator(true)` |
| `**` | Zero or more path segments | Matches nested subtrees |
| `access: read \| readwrite` | Read-only vs read+write grant | `readwrite` satisfies a read query; `read` denies a write query |

**Evaluation order for paths:** Normalize `~` and lexical `..` (and canonicalize existing symlinks at enforcement time). Check all `path` primitives matching the target: if any grants `readwrite`, effective access is `readwrite`; else if any grants `read`, effective access is `read`; else **Deny** (`default deny`). `policy.rules == read_only` caps write queries to **Deny** (`"environment policy is read_only"`).

### `explain()`

`environments::explain(envs: &[&Environment], target: ExplainTarget) -> ExplainResult` evaluates one environment (UI detail tab, `env_test`) or a session's active set (multi-env merge: deny beats allow across all active envs; allows union).

## 5. Lifecycle & Multi-Environment Merge

```
env_put ──► draft ──(env_test attaches checks)──► env_draft card ──(Human Approve)──► approved
                                                                                         │
  ┌────────────────────────── auto_off timer / human toggle off ◄────────────────────────┤
  │                                                                                      ▼
  ▼                                                                             active on session
teardown:                                                                   (human UI switch OR
  1. Remove from sessions.environments & ToolRegistry                        env_request → Human Allow)
  2. Kill env-bound process groups (PTYs, guarded jobs, ACP children)
  3. Stop per-env MCP instances & re-hide env-only MCP servers
  4. Stop session proxy (if no guarded env remains) & wipe <runtime>/env/<session>/
```

- **Drafts cannot be activated.** `set_session_environments` and `env_request` reject any env with `status != Approved`.
- **Re-editing an approved env** via `env_put` sets `status: draft` (it cannot silently mutate an approved bundle; sessions currently running it keep their materialized snapshot until toggled off/on, and the UI flags it as stale).
- **Auto-off timer:** When an env with `policy.auto_off: Some(d)` is activated on a session, the supervisor records `expires_at_ms = now + d` (in memory + broadcast via `SessionEnvironmentsChanged`). When it fires, the supervisor runs the same teardown path as a human toggle-off and injects a system notice into the session.
- **Multi-environment merge** (when a session activates `[env_a, env_b]` in order; updated 2026-12-04, see §26):
  - `var`, `secret`, `file`, `socket`: materialized per environment into `<runtime>/env/<session>/envs/<name>/` (with L2 collision detection across active envs on activation) and injected **per call** ONLY into process spawns (`shell`/`start`/`show_pty`) that explicitly name the environment in `env: ["<name>"]`, and into that environment's per-env MCP instances. Default session shells/PTYs receive no environment credentials.
  - `path`, `host`: union of allows for guard; per-call attribution matches each env's own explicit `path` grants and positive `host` allow rules.
  - `mcp`: union of servers; per-server env maps apply to the env(s) listing that server.
  - `policy.rules`: evaluated **per call** — strictest among the environments that call USES (`read_only > ask_all > ask_writes > normal`); a call using no environment gets only the session's normal approval settings.
  - `policy.guard` / `policy.fence`: strictest wins session-wide (`sandboxed > off`, `strict > standard > open`; session-wide by owner decision 2026-12-04 — see §26).
  - `policy.inherit_to_subagents`: subagents inherit their parent's active set (narrow-only); the same per-call attribution applies inside the child.

## 6. Materialization Per Surface

When active environments change on `session`, `environments::materialize()` resolves all `{{secret:…}}` placeholders in `secret`, `file.content`, and `mcp.env` through the existing `tools::secrets` async resolver (`resolve_external` + `expand_with`, `crates/tools/src/secrets.rs`), registers every expanded value with `Vault::remember_external` (`crates/secrets/src/vault.rs#L1156`, `#L1599-L1645`) so output scrubbing covers it, writes generated files to `<runtime>/env/<session>/<filename>` (`0700` dir, `0600` files, atomic temp+rename), and produces a `MaterializedEnv` snapshot.

| Surface | Code Anchor | Host tier (`guard: off`) | Guard tier (`guard: sandboxed`) | Teardown on env-off |
|---|---|---|---|---|
| `shell()` | `crates/tools/src/shell.rs#L102-L115`, `#L284-L340` | Export `MaterializedEnv.env` onto the session's in-process `brush` `Shell` before each call; track injected keys so env-off unsets them. | Bypass in-process `brush`; run each call via `SpawnWrap` (`t guard-exec --policy … -- bash -c …`) carrying `cwd` + exported vars (§7). | Kill running shell jobs belonging to the session; drop/reset session shell overlay. |
| `start()` / PTY | `crates/tools/src/pty.rs#L3608-L3636` | Inject `MaterializedEnv.env` onto `CommandBuilder` before per-call `args.env` (per-call args override). | Wrap `CommandBuilder` program/argv via `SpawnWrap::wrap_command`. | Tag `ProcessTree` with env-activation epoch; SIGTERM→SIGKILL all tagged PTY trees. |
| MCP servers | `crates/tools/src/mcp.rs#L2464-L2515`, `crates/tools/src/registry.rs#L640-L648` | Unbound servers listed in `mcp` are unhidden for the session (`McpAccess`/session visibility). Servers with `env` overrides spawn a per-`(env_key, server)` stdio/HTTP instance in `McpManager`. | Env-listed stdio servers spawn per-session/per-env wrapped via `SpawnWrap::wrap_command`. | Close per-env MCP instances (killing their stdio child process); re-apply session hidden set. |
| ACP harnesses | `crates/agent/src/supervisor.rs#L1462-L1527` | Inject `MaterializedEnv.env` onto `entry_cfg` / `proc_cfg` at spawn. | Wrap `proc_cfg` via `SpawnWrap::wrap_command` with harness inner sandbox disabled (§7). | Terminate env-bound ACP child process group (re-spawns clean on next turn). |

### Policy Integration (`AlwaysAskWhy::Environment`) — updated 2026-12-04

In `crates/tools/src/approval.rs`, `AlwaysAskWhy::Environment { name: String, envs: Vec<String> }` (`name` is the primary/strictest env for wire compatibility; `envs` lists all active envs used by the call; Display: `"environment <name>"` or `"environments <a, b>"`).
In `crates/tools/src/registry.rs` and `crates/tools/src/guard_gate.rs`:
- Each active session overlay carries `per_env: Vec<PerEnvOverlay>` (per-env `rules`, explicit `path_grants`, `host_rules`, `mcp_servers`, `mcp_env`, `env`, `config_dir`, `sockets`).
- For every tool call, `guard_gate::attribute_call_envs()` computes the subset of active environments the call **USES** (§26): MCP server listed in `E.mcp`, file/path tool targeting `E`'s explicit path grants, network tool matching `E`'s positive host allow rules (not deny-only), process-spawning tool (`shell`/`start`/`show_pty`) naming `E` in `env` (or `send`/`screen`/`wait` on a PTY started with `E`), or an `env_*` tool acting on `E`.
- In `effective()`:
  1. If any used env has `rules == ReadOnly` and `risk >= Risk::Mutating` → return `PolicyAction::Deny` (reason: `"environment <name> is read-only"`).
  2. In `always_with_args()`: among the used envs, if the strictest asking rule is `AskAll` (non-loop-local) or (`AskWrites && risk >= Risk::Mutating`), and not waived by matching L6 allow patterns for every asking env → return `Some(AlwaysAskWhy::Environment { name, envs })`.
  3. If the call uses **no** active environment, no environment rules apply — only the session's normal approval settings govern it (approvals off ⇒ no ask).
- Because environment asks flow through 219's existing `always()` choke point, they force a human-answered card even when `tools.approvals: false` or the session pin is off, suppress the double (`crates/double/src/actor.rs`), and deny when `owner_absent`. Allow patterns remain scoped per `(session, env)` and are consulted only for calls attributed to that env.

## 7. Guard Mode (`guard: sandboxed`)

Guard mode enforces `path` and `host` rules at the OS kernel boundary using the `nono` crate (`nono = "0.82"`, Apache-2.0, `https://docs.rs/nono`).

1. **Never sandbox the daemon.** `nono::Sandbox::apply_auto` is irreversible and process-wide. Instead, the daemon writes a short-lived JSON policy file `<runtime>/guard-policies/<session>-<ulid>.json` (`0600`) and spawns every guarded child through the trampoline subcommand:
   ```
   t guard-exec --policy <path> -- <program> [args...]
   ```
   `t guard-exec` reads and immediately unlinks `--policy`, builds a `nono::CapabilitySet`, calls `nono::Sandbox::apply_auto(&caps)`, and `execvp`s `<program> [args...]` (or exits non-zero if `apply_auto` fails—strict fail-closed).
2. **Compiling `CapabilitySet`:**
   - **System defaults:** platform-minimal read-only roots (`/usr`, `/bin`, `/sbin`, `/lib`, `/lib64`, `/System`, `/Library/Frameworks`, `/opt/homebrew`, `/etc/ssl`, `/etc/resolv.conf`, `/dev/null`, `/dev/urandom`, `/dev/tty` for PTY) plus a per-session writable temp dir `<runtime>/env/<session>/tmp` (`TMPDIR`).
   - **Session config dir:** `<runtime>/env/<session>/` granted read-only (policy files live outside it in sibling `<runtime>/guard-policies/`).
   - **Session `cwd`:** granted `readwrite` (or `read` when `policy.rules == read_only`).
   - **Environment `path` primitives:** globs expanded at spawn time (bounded walk, max 512 roots; non-existent concrete parents allowed on nearest existing dir or skipped for reads) mapped to `nono` `AccessMode::Read` or `AccessMode::ReadWrite`.
   - **Network:** `NetworkMode::ProxyOnly { port }` pointing exclusively at the session's loopback proxy port (`127.0.0.1:<port>`). All other outbound sockets are blocked by Seatbelt / Landlock+seccomp.
3. **In-daemon session proxy:** Each guarded session starts a lightweight HTTP CONNECT + SOCKS5 listener bound to `127.0.0.1:0` inside the daemon (torn down when the last guarded env turns off). For every CONNECT / SOCKS5 request:
   - Parse target `host:port`.
   - Resolve DNS inside the daemon, check **both** the requested hostname and every resolved IP against `environments::explain()` (closing DNS-rebinding attacks against `169.254.169.254` and RFC 1918 ranges).
   - If denied, return `403 Forbidden` (CONNECT) / `0x02 Connection not allowed` (SOCKS5) and log an audit line (visible in `env_test` and session logs).
   - Inject `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `http_proxy`, `https_proxy`, `all_proxy` (`http://127.0.0.1:<port>` / `socks5h://127.0.0.1:<port>`) and clear `NO_PROXY` / `no_proxy` (`""`).
4. **Shell persistence simplification for guarded sessions:** In-process `brush` cannot enter a Seatbelt/Landlock sandbox without sandboxing the daemon. For guarded sessions only, `shell()` bypasses `brush` and executes each call through `t guard-exec --policy <p> -- bash -c "<user_cmd>"` with a lightweight epilogue writing final `pwd` and `export -p` diff into `<runtime>/env/<session>/shell-state.json`. **Documented trade-off:** `cwd` and exported scalar env vars persist across `shell()` calls; shell functions, aliases, non-exported locals, and background shell jobs do not (a full persistent sandboxed shell worker is deferred to a later phase).
5. **Platform support & nested Seatbelt:**
   - **macOS (Seatbelt) and Linux (Landlock + seccomp):** supported.
   - **Windows:** `guard: sandboxed` refuses to start with an explicit error (`"guard: sandboxed is not supported on Windows; set guard: off or run on macOS/Linux"`). Never silently downgrades.
   - **Nested Seatbelt (macOS exit 71):** macOS forbids `sandbox_init` inside an already-sandboxed process (child fails with `EX_OSERR` = exit 71). When spawning ACP harnesses (Claude Code, Codex, etc.) under `guard: sandboxed`, `supervisor.rs` passes the harness's own sandbox-disable flag/env (e.g., `CLAUDE_CODE_DISABLE_SANDBOX=1`, Codex `--sandbox danger-full-access` inside our outer `nono` jail) so theuth's outer sandbox is the single kernel boundary.

## 8. Tools API

All six tools are registered by `EnvironmentsPlugin` into `ToolRegistry`.

| Tool | Risk | Human-only? | Purpose |
|---|---|---|---|
| `env_list` | `ReadOnly` | No | List all environments (`name`, `title`, `color`, `status`, `policy`, active on current session). |
| `env_get` | `ReadOnly` | No | Return full environment definition (placeholders intact, never values) + last `checks`. |
| `env_put` | `Mutating` | No | Create or replace `<name>.yaml`. **Always writes `status: draft`**; validates names, wildcards, and secret-ref syntax (warns on suspected raw secret literals; the skill handles moving secrets to the vault). |
| `env_test` | `Mutating` | No | Materialize a `draft` or `approved` env into a temporary test dir (and guard proxy if `guard: sandboxed`), run probe commands + `explain()` / live-blocked `deny_path` and `deny_host` probes, attach `checks` to the env file, and return the report. |
| `env_draft` | `ReadOnly` (card) | Approve button is human-only | Render an `EnvDraftCard` deliverable in chat listing one or more draft env names, their primitives summary, and `env_test` check badges. Pressing **Approve** calls `approve_environment` (human press rule). |
| `env_request` | `Mutating` (`HUMAN_ONLY`) | **Yes** | Agent asks the user to activate one or more `approved` environments on the current session (with optional reason). Raises a human-only approval card; Allow activates them on the session, Deny returns declined. |

## 9. RPCs & Events

Session-scoped RPCs live on `AgentToolingApi` (`crates/agent/src/rpc_tooling.rs`, forwarded to session owner via `forward::route`). CRUD/explain/approve/test RPCs live on `EnvironmentsApi` (`crates/environments/src/rpc.rs`, audience `owner`).

- **Human-press enforcement (219 §2.4):** `approve_environment` and activating an env via `set_session_environments(..., on: true)` check caller origin: direct authenticated desktop/iOS UI press executes immediately; internal connection (agent/MCP/TUI/forwarded) raises a human-only card (`env.approve` / `env.activate`). Turning an env **off** is never gated (making a session less privileged is always safe).
- **Topic & Events:** topic `environments.changed` emits:
  - `EnvironmentsChanged { name: String, kind: "put" | "approved" | "deleted" | "tested" }`
  - `SessionEnvironmentsChanged { session: SessionId, active: Vec<ActiveEnvSummary> }`

## 10. UI (`crates/desktop/ui`)

- **No sidebar item.** Discovery is through Settings and the chat composer.
- **Settings tab:** Add `{ id: 'environments', label: 'Environments', icon: Layers, scope: 'mesh', Component: EnvironmentsSettings }` to the `security` category (`crates/desktop/ui/src/components/settings/categories/security.tsx`, `TAB_IDS` in `registry.ts#L38-L54`). List shows title, color dot, status badge (`draft` / `approved`), guard badge (`sandboxed`), rules badge (`ask_all` / `read_only`), active session count, and New/Delete controls.
- **Detail route:** `/settings/environments/$name` (`crates/desktop/ui/src/routes/settings.environments.$name.tsx`), registered in `BUILTIN_VIEWS` (`crates/desktop/ui/src/lib/view-catalog.ts`) with `detail_template: '/settings/environments/<name>'` so agents can open it beside a chat via `show_view`. Five tabs:
  1. **Composition** — primitives grouped by kind (`Variables`, `Secrets`, `Files`, `Paths`, `Hosts`, `MCP servers`) + policy editor (editing an approved env saves as draft or prompts re-approval).
  2. **Effective access** — interactive tester: pick `Host` or `Path` (read/write), type a target, calls `explain_environment` and displays `Allow` / `Deny` + matched rule + reason.
  3. **Checks** — last `env_test` results (command / deny_path / deny_host rows with pass/fail) + **Run checks** button.
  4. **History** — file revision log / last updated timestamp and `created_by`.
  5. **Used by** — active sessions currently carrying this environment with jump links (`/c/$session`) and one-click **Turn off**.
- **Composer `+` menu (`Composer.tsx#L1960-L1983`):** Add an **Environments** entry opening `EnvironmentsSheet`—a switch list of all `approved` environments (toggling calls `set_session_environments`), plus a collapsed "Drafts (N)" footer linking to `/settings/environments/$name`.
- **Active chips above composer (`BackgroundArea.tsx` / `TrayItems.tsx`):** When a session has active environments, render compact chips with color dot, title, optional `auto_off` live countdown (reusing `countdown()` in `BackgroundArea.tsx#L44-L51`), and `×` button to deactivate. Environments with `policy.rules === 'ask_all'` use orange warning styling (`border-warning-border bg-warning-bg text-warning`).
- **Chat `EnvDraftCard` (`MessageTool.tsx#L102`, `ToolRunCard.tsx#L36`):** Add `env_draft` to `DELIVERABLE_TOOLS` and render `EnvDraftCard` showing proposed environments, primitive counts, `checks` status, link to inspect in Settings, and **Approve** / **Dismiss** buttons.
- **ApprovalCard band (`ApprovalCard.tsx#L114-L132`):** When `approval.always_ask_why?.kind === 'environment'`, render a top environment band (`Environment: <name>`) matching the environment's color (orange for `ask_all`) and update `alwaysAskWhyText` in `lib/always-ask.ts`.

## 11. Security Notes & Residuals

- **Secrets never persisted in YAML:** `env_put` stores only `{{secret:…}}` refs; expansion happens in memory at materialize time into `0600` files under `<runtime>/env/<session>/` (in the OS runtime/temp dir, never replicated) and every expanded value is pushed into `Vault::remember_external` for tool-output redaction.
- **Private/metadata SSRF protection:** The guard proxy resolves DNS in the daemon and rejects private, loopback, link-local, and `169.254.169.254` targets even behind `*` or a rebinding public domain.
- **Host-tier residual (`guard: off`):** Without `guard: sandboxed`, `path` and `host` primitives are advisory (still inspectable via `explain()` and `env_test` static checks, not kernel-enforced). The UI badges `guard: off` clearly as "Unconfined (policy + overlay only)".
- **Materialized file lifetime:** `<runtime>/env/<session>/` holds expanded secrets in `file` primitives while the env is active (mode `0600`). A crash leaves files until the next daemon startup sweep, which purges `<runtime>/env/*`.
- **Direct hand-edits on disk:** Editing `<data_dir>/environments/<name>.yaml` directly bypasses `env_put` (same trust boundary as `config.yaml` and `agents/*.md`—the local user already owns `<data_dir>`).
- **MCP HTTP headers:** Non-stdio HTTP MCP servers receive `mcp.env` as header expansion variables on a per-env `StreamableHttpClientTransport` instance; if an HTTP MCP server points at a private host, its network traffic runs in the daemon (not through the child guard proxy).

## 12. Non-Goals (deferred to later phases)

- **`guard: vm` tier** (routing a session onto a microsandbox VM; enum variant `GuardMode::Vm` is parsed/reserved and rejected with an explicit "not implemented" error).
- **Windows guard mode** (AppContainer/job-object confinement; Windows fails closed when `guard: sandboxed`).
- **Credential brokering / local STS endpoint** (short-lived token vending without writing long-lived tokens into config files).
- **Phantom / proxy-injected tokens** (replacing secret headers at the proxy so the child process never sees the real secret).
- **Full persistent sandboxed shell worker** (retaining bash functions/aliases across guarded `shell()` calls).

---

## 13. Shared Contract (verbatim)

Builders across Lanes A, B, C, and D MUST implement these exact types, names, schemas, and signatures without drift.

### 13.1 YAML Schema (`<data_dir>/environments/<name>.yaml`)

```yaml
name: string                 # ^[a-z0-9][a-z0-9-]{0,47}$ (matches filename stem)
title: string                # 1..=80 chars
color: neutral | blue | green | orange | red | purple   # default: neutral
status: draft | approved     # env_put always writes draft
created_by: string           # "human" | "agent:<session_id>"
primitives:                  # ordered list, 0..=256 items
  - { kind: var,    key: string, value: string }
  - { kind: secret, key: string, ref: string }          # {{secret:NAME|aws/...|bw/...}}
  - { kind: file,   filename: string, content: string, env?: string, mode?: u32 } # mode default 0o600
  - { kind: path,   glob: string, access: read | readwrite }
  - { kind: host,   rule: string }                      # [!]<wildcard|host[:port]|cidr[:port]>
  - { kind: mcp,    server: string, env?: { <key>: string } }
policy:
  rules: normal | ask_writes | ask_all | read_only      # default: normal
  guard: off | sandboxed | vm                           # default: off; vm rejected in v1
  auto_off: string | null                               # e.g. "30m", "2h"; null = no timer
  inherit_to_subagents: bool                            # default: false
checks:                                                 # optional; written by env_test
  ran_at: string                                        # RFC3339 UTC
  passed: bool
  items:
    - { kind: command | deny_path | deny_host, target: string, ok: bool, detail: string }
```

### 13.2 Rust Types (`crates/environments/src/model.rs`)

```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum EnvColor { #[default] Neutral, Blue, Green, Orange, Red, Purple }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum EnvStatus { #[default] Draft, Approved }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PolicyRules { #[default] Normal, AskWrites, AskAll, ReadOnly }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum GuardMode { #[default] Off, Sandboxed, Vm }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PathAccess { Read, Readwrite }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Primitive {
    Var { key: String, value: String },
    Secret { key: String, #[serde(rename = "ref")] secret_ref: String },
    File { filename: String, content: String, #[serde(default)] env: Option<String>, #[serde(default)] mode: Option<u32> },
    Path { glob: String, access: PathAccess },
    Host { rule: String },
    Mcp { server: String, #[serde(default)] env: BTreeMap<String, String> },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EnvPolicy {
    #[serde(default)] pub rules: PolicyRules,
    #[serde(default)] pub guard: GuardMode,
    #[serde(default)] pub auto_off: Option<String>,
    #[serde(default)] pub inherit_to_subagents: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CheckKind { Command, DenyPath, DenyHost }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CheckItem { pub kind: CheckKind, pub target: String, pub ok: bool, pub detail: String }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CheckReport { pub ran_at: String, pub passed: bool, pub items: Vec<CheckItem> }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Environment {
    pub name: String,
    pub title: String,
    #[serde(default)] pub color: EnvColor,
    #[serde(default)] pub status: EnvStatus,
    #[serde(default)] pub created_by: String,
    #[serde(default)] pub primitives: Vec<Primitive>,
    #[serde(default)] pub policy: EnvPolicy,
    #[serde(default)] pub checks: Option<CheckReport>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExplainTarget {
    Host { target: String },
    Path { target: String, #[serde(default)] write: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AccessDecision { Allow, Deny }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ExplainResult {
    pub decision: AccessDecision,
    pub rule: Option<String>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ActiveEnvSummary {
    pub name: String,
    pub title: String,
    pub color: EnvColor,
    pub rules: PolicyRules,
    pub guard: GuardMode,
    pub expires_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PrimitiveCounts {
    pub var: u32, pub secret: u32, pub file: u32, pub path: u32, pub host: u32, pub mcp: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EnvironmentSummary {
    pub name: String,
    pub title: String,
    pub color: EnvColor,
    pub status: EnvStatus,
    pub rules: PolicyRules,
    pub guard: GuardMode,
    pub auto_off: Option<String>,
    pub primitive_counts: PrimitiveCounts,
    pub checks_passed: Option<bool>,
    pub active_sessions: Vec<SessionId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionEnvironmentsState {
    pub active: Vec<ActiveEnvSummary>,
    pub inherited: Vec<String>,
}

/// Output of `environments::materialize()` (in-memory only; never serialized to disk).
pub struct MaterializedEnv {
    pub config_dir: PathBuf,
    pub env: BTreeMap<String, String>,              // merged var + expanded secret + file env vars
    pub files: Vec<PathBuf>,                        // written under config_dir (mode 0600)
    pub mcp_servers: BTreeMap<String, BTreeMap<String, String>>, // server -> expanded env overrides
    pub secret_refs: Vec<String>,                   // placeholders expanded & registered with scrubber
}
```

And in `crates/tools/src/approval.rs`:
```rust
pub enum AlwaysAskWhy {
    Entries { entries: Vec<String> },
    ConfigWrite,
    McpAdmin,
    Unreadable,
    Environment { name: String }, // 232
}
```

### 13.3 `SpawnWrap` Hook Signature (`crates/tools/src/spawn_wrap.rs`)

Lane A defines this module in `crates/tools` and calls it from `shell.rs`, `pty.rs`, `mcp.rs`, and `supervisor.rs`. Lane B implements `SpawnWrap` inside `crates/guard` and installs it via `install_spawn_wrap(...)` at plugin start.

```rust
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardPathGrant {
    pub glob: String,
    pub write: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardProfile {
    pub session: SessionId,
    pub env_names: Vec<String>,
    pub config_dir: PathBuf,
    pub cwd: PathBuf,
    pub read_only: bool,
    pub paths: Vec<GuardPathGrant>,
    pub host_rules: Vec<String>, // exact raw rules from active envs
}

#[derive(Clone, Debug)]
pub struct SpawnSpec {
    pub session: SessionId,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub is_pty: bool,
}

#[derive(Clone, Debug)]
pub struct WrappedCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Optional policy file created for this spawn (unlinked by trampoline or on drop).
    pub policy_file: Option<PathBuf>,
}

#[async_trait::async_trait]
pub trait SpawnWrap: Send + Sync {
    /// Start or update the session's guard proxy and store its compiled profile.
    async fn configure_session(&self, profile: GuardProfile) -> anyhow::Result<()>;
    /// Tear down the session's guard proxy and remove its profile.
    async fn clear_session(&self, session: SessionId) -> anyhow::Result<()>;
    /// True if `session` currently has `guard: sandboxed` active.
    fn is_guarded(&self, session: SessionId) -> bool;
    /// Rewrite `spec` into `t guard-exec --policy <file> -- <program> <args...>`
    /// plus proxy env vars (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`).
    /// Returns `Err` on unsupported OS (Windows) — never falls back silently.
    async fn wrap_command(&self, spec: SpawnSpec) -> anyhow::Result<WrappedCommand>;
    /// Execute one `shell()` script inside the sandboxed trampoline (`bash -c`),
    /// loading/persisting `cwd` and exported vars under `<config_dir>/shell-state.json`.
    async fn wrap_shell(
        &self,
        session: SessionId,
        script: &str,
        cwd: &Path,
        per_call_env: &BTreeMap<String, String>,
        persist_state: bool,
    ) -> anyhow::Result<WrappedCommand>;
}

pub fn install_spawn_wrap(wrap: Arc<dyn SpawnWrap>);
pub fn spawn_wrap() -> Option<Arc<dyn SpawnWrap>>;
```

### 13.4 RPC Methods & Wire JSON

| Method | Trait | Request JSON | Response JSON |
|---|---|---|---|
| `list_environments` | `EnvironmentsApi` | `{}` | `EnvironmentSummary[]` (`{ name, title, color, status, rules, guard, auto_off, primitive_counts: { var, secret, file, path, host, mcp }, checks_passed: bool \| null, active_sessions: string[] }`) |
| `get_environment` | `EnvironmentsApi` | `{ "name": "acme-prod" }` | `Environment` |
| `put_environment` | `EnvironmentsApi` | `{ "env": Environment }` | `Environment` (returned with `status: "draft"`) |
| `approve_environment` | `EnvironmentsApi` | `{ "name": "acme-prod" }` | `Environment` (`status: "approved"`; human press rule) |
| `delete_environment` | `EnvironmentsApi` | `{ "name": "acme-prod" }` | `{ "deleted": true, "detached_sessions": string[] }` |
| `test_environment` | `EnvironmentsApi` | `{ "name": "acme-prod", "commands"?: string[], "deny_paths"?: string[], "deny_hosts"?: string[] }` | `CheckReport` |
| `explain_environment` | `EnvironmentsApi` | `{ "name": "acme-prod", "target": ExplainTarget }` | `ExplainResult` |
| `get_session_environments` | `AgentToolingApi` | `{ "session": "<uuid>" }` | `{ "active": ActiveEnvSummary[], "inherited": string[] }` |
| `set_session_environments` | `AgentToolingApi` | `{ "session": "<uuid>", "name": "acme-prod", "on": true }` | `{ "active": ActiveEnvSummary[], "inherited": string[] }` |

### 13.5 Agent Tools & Arguments

- `env_list()` → JSON array of `EnvironmentSummary` + `active_here: bool`.
- `env_get({ name: string })` → JSON `Environment`.
- `env_put({ env: Environment })` → JSON `Environment` (always `status: "draft"`).
- `env_test({ name: string, commands?: string[], deny_paths?: string[], deny_hosts?: string[] })` → JSON `CheckReport`.
- `env_draft({ names: string[], summary?: string })` → deliverable card receipt `{ names, drafts: EnvironmentSummary[] }`.
- `env_request({ names: string[], reason: string })` → `{ activated: string[], denied: string[] }` (`HUMAN_ONLY`).

### 13.6 `SessionSummary` & Migration

- Migration `crates/agent/migrations/0083_session_environments.sql`:
  `ALTER TABLE sessions ADD COLUMN environments TEXT NULL;`
- Bump `SESSIONS_WIRE_SCHEMA`: `80` → `83`.
- `SessionSummary` (`crates/agent/src/lib.rs#L3540`): add `#[serde(default)] pub environments: Vec<String>`.

---

## 14. Implementation Lanes (disjoint file ownership)

Four builders work in parallel in the same worktree without touching each other's files. A final ~25-line integration pass wires Cargo dependencies, `main.rs`, TS bindings, and the wire schema snapshot.

| Lane | Scope | Owned files (strictly disjoint) |
|---|---|---|
| **Lane A — Rust core** | New `crates/environments` (model, YAML load/save + `mirror_at`, validation, wildcard matcher + `explain`, `materialize()` with secret expansion & scrubber registration, 6 tools, `EnvironmentsApi` RPCs, `EnvironmentsPlugin`); `SpawnWrap` hook definition; `AlwaysAskWhy::Environment` + `ToolRegistry` policy & MCP unhiding; `sessions.environments` migration `0083` + store + `SessionSummary` + `get/set_session_environments` RPCs; host-tier overlay & `SpawnWrap` calls in `shell.rs`, `jobs.rs`, `pty.rs`, `mcp.rs`, `supervisor.rs` (including subagent inheritance, auto-off timers, and teardown). | `crates/environments/**`, `crates/tools/src/spawn_wrap.rs`, `crates/tools/src/lib.rs`, `crates/tools/src/approval.rs`, `crates/tools/src/registry.rs`, `crates/tools/src/shell.rs`, `crates/tools/src/jobs.rs`, `crates/tools/src/pty.rs`, `crates/tools/src/mcp.rs`, `crates/agent/migrations/0083_session_environments.sql`, `crates/agent/src/store.rs`, `crates/agent/src/lib.rs`, `crates/agent/src/supervisor.rs`, `crates/agent/src/rpc_tooling.rs`, `crates/agent/src/rpc_sessions.rs` |
| **Lane B — Guard** | New `crates/guard` (`nono` 0.82 `CapabilitySet` compiler, glob expansion, `GuardSpawnWrap` implementing `tools::spawn_wrap::SpawnWrap`, in-daemon HTTP CONNECT + SOCKS5 filtering proxy with DNS-rebinding check, guarded `shell` state epilogue, `GuardPlugin`, Windows fail-closed check) + CLI handler `t guard-exec --policy <file> -- <cmd...>`. | `crates/guard/**`, `crates/theuth/src/guard_cli.rs` |
| **Lane C — UI** | Settings tab `environments` under Security + detail route `/settings/environments/$name` (5 tabs: Composition, Effective access, Checks, History, Used by) + `view-catalog.ts` registration; Composer `+` menu "Environments" + `EnvironmentsSheet`; active env chips + orange `ask_all` style + `auto_off` countdown in `BackgroundArea.tsx` / `TrayItems.tsx`; chat `EnvDraftCard` (`MessageTool.tsx`, `ToolRunCard.tsx`); `ApprovalCard.tsx` environment band + `always-ask.ts`. Calls exact §13.4 RPCs. | `crates/desktop/ui/src/components/environments/**`, `crates/desktop/ui/src/routes/settings.environments.$name.tsx`, `crates/desktop/ui/src/components/settings/registry.ts`, `crates/desktop/ui/src/components/settings/categories/security.tsx`, `crates/desktop/ui/src/lib/view-catalog.ts`, `crates/desktop/ui/src/components/chat/Composer.tsx`, `crates/desktop/ui/src/components/chat/BackgroundArea.tsx`, `crates/desktop/ui/src/components/chat/TrayItems.tsx`, `crates/desktop/ui/src/components/chat/MessageTool.tsx`, `crates/desktop/ui/src/components/chat/ToolRunCard.tsx`, `crates/desktop/ui/src/components/chat/ApprovalCard.tsx`, `crates/desktop/ui/src/lib/always-ask.ts`, `crates/desktop/ui/src/lib/rpc.ts` |
| **Lane D — Skill** | Discovery & composition skill: location catalog (AWS, GCP, Azure, kube, S3-compatible, Docker, Git hosts, package registries, Terraform, SSH, Vault tokens, PaaS CLIs), commands to list profiles/contexts safely without dumping secrets, spotting secrets in dotfiles and moving them to the vault via `secret_request` / `t --secret-set` without reading values, composing minimal `env_put` → `env_test` → `env_draft` flows, and disabling inner ACP sandboxes under `guard: sandboxed`. | `skills/environments.md` |

### Post-lane integration pass (integrator only, ~25 lines)
1. Root `Cargo.toml`: add `environments`, `guard`, and `nono = "0.82"` to `[workspace.dependencies]`.
2. `crates/theuth/Cargo.toml` & `crates/theuth/src/main.rs`: register `EnvironmentsPlugin` and `GuardPlugin`, wire `Cmd::GuardExec` → `guard_cli::run`, and install `("environments.md", environments::ENVIRONMENTS_SKILL.to_owned())` in `first_run()`.
3. Compile fixes for the new `AlwaysAskWhy::Environment` variant in `crates/tui`, `crates/slack`, `crates/telegram`, `crates/signal`.
4. Regenerate bindings & fixtures: `just wire-schema-accept`, `just ts-desktop`, plus workspace tests (`cargo test -p environments -p guard -p tools -p agent`, `bun run check`, `bunx vitest run`).


## 15. Orchestrator amendments (binding; override §13–14 where they differ)

1. **Lane A is split in two** so the dependency direction stays `environments → tools` (tools must never depend on environments):
   - **Lane A1 — environments crate:** owns `crates/environments/**` except `crates/environments/ENVIRONMENTS_SKILL.md`. Model, YAML store + `replica::files::mirror_at`, validation, wildcard matcher + `explain`, `materialize()`, secret expansion + scrubber registration, the six tools, `EnvironmentsApi` RPCs, `EnvironmentsPlugin`, auto-off timers. It implements the `EnvOverlay` hook below and installs it with `tools::spawn_wrap::install_env_overlay`. `pub const ENVIRONMENTS_SKILL: &str = include_str!("../ENVIRONMENTS_SKILL.md");` lives in its `lib.rs`.
   - **Lane A2 — session + tools plumbing:** owns `crates/tools/src/{spawn_wrap,lib,approval,registry,shell,jobs,pty,mcp}.rs`, `crates/agent/migrations/0083_session_environments.sql`, `crates/agent/src/{store,lib,supervisor,rpc_tooling,rpc_sessions}.rs`. Defines `SpawnWrap` (§13.3) and `EnvOverlay` (below), calls them at every spawn, adds `AlwaysAskWhy::Environment`, the policy checks, MCP unhiding, the session column, `get/set_session_environments`, and subagent inheritance.
2. **`EnvOverlay` hook** (in `crates/tools/src/spawn_wrap.rs`, next to `SpawnWrap`):
```rust
#[derive(Clone, Debug, Default)]
pub struct SessionOverlay {
    pub env_names: Vec<String>,
    pub env: BTreeMap<String, String>,                          // vars + expanded secrets + file env vars
    pub config_dir: Option<PathBuf>,
    pub mcp_env: BTreeMap<String, BTreeMap<String, String>>,    // server -> env overrides
    pub mcp_servers: Vec<String>,                               // servers to unhide for this session
    pub rules: Option<String>,                                  // strictest active: "normal"|"ask_writes"|"ask_all"|"read_only"
    pub rules_env: Option<String>,                              // name of the env that set `rules`
    pub guarded: bool,
}
#[async_trait::async_trait]
pub trait EnvOverlay: Send + Sync {
    /// Materialized overlay for `session`'s active environments; None when the session is bare.
    async fn overlay(&self, session: SessionId) -> anyhow::Result<Option<SessionOverlay>>;
    /// Active env names changed for `session` (toggle, auto-off, delete): rematerialize and
    /// reconfigure guard. Called by A2's `set_session_environments` after persisting.
    async fn session_changed(&self, session: SessionId, active: Vec<String>) -> anyhow::Result<()>;
}
pub fn install_env_overlay(o: Arc<dyn EnvOverlay>);
pub fn env_overlay() -> Option<Arc<dyn EnvOverlay>>;
/// Cheap sync read used by the policy path (`ToolRegistry::effective`); A2 keeps it updated
/// from `session_changed`/overlay results. Returns (rules, env_name).
pub fn session_rules(session: SessionId) -> Option<(String, String)>;
pub fn set_session_rules(session: SessionId, rules: Option<(String, String)>);
```
   Bare sessions: `overlay()` returns `None` and every spawn path behaves exactly as before (no allocation, no behaviour change).
3. **Skill file** is `crates/environments/ENVIRONMENTS_SKILL.md` (Lane D owns it exclusively), installed by `first_run()` in the integration pass like the decks built-in skill. Not `skills/environments.md`.
4. `SESSIONS_WIRE_SCHEMA` 80 → 83 is correct (house convention: the value names the migration).
5. Integration pass (Cargo.toml wiring, `main.rs`, compile fixes in tui/slack/telegram/signal, wire-schema accept, ts bindings) is done by the orchestrator, not a lane.


## 16. Sign-in flows (`login` primitive) — owner ruling 2026-12-03

SSO and other browser/device sign-ins (AWS IAM Identity Center, `gcloud auth login`, `az login`, `tsh login`, `argocd login --sso`, `op signin`) cannot run inside an agent sandbox and must never be started by an agent. They are a seventh primitive.

### 16.1 Schema
```yaml
- kind: login
  name: corp-sso                       # unique within the env, ^[a-z0-9][a-z0-9-]{0,47}$
  command: "aws sso login --sso-session corp"
  check: "aws sts get-caller-identity --profile prod-admin"   # exit 0 = signed in
  device_code: false                   # true: append the tool's device-code flag (AWS: --use-device-code) and show URL+code on the card instead of opening a browser
  grants:                              # extra paths the guarded sandbox needs for this login's caches
    - { glob: "~/.aws/sso/cache/<sha1>.json", access: readwrite }
    - { glob: "~/.aws/cli/cache/**", access: readwrite }
```
```rust
// added to Primitive (crates/environments/src/model.rs)
Login { name: String, command: String, #[serde(default)] check: Option<String>,
        #[serde(default)] device_code: bool, #[serde(default)] grants: Vec<LoginGrant> },
pub struct LoginGrant { pub glob: String, pub access: PathAccess }
```
`PrimitiveCounts` gains `login: u32`.

### 16.2 Behaviour
- **Health.** When an env is active, each `login.check` runs (host tier, unsandboxed, the env's vars applied, 15 s timeout) at activation, every 10 min, and on demand. State per login: `ok | expired | unknown | running`. A failing check marks the env `needs_login`.
- **Agent side.** Agents never run `command`. On an auth failure they call `env_login({ env, login })` (risk: human-only) which posts a sign-in card in the chat; the tool returns `{ requested: true }` immediately. The model may then wait or continue other work.
- **Human press only.** The card's / chip's **Sign in** button calls RPC `run_environment_login`; theuth runs `command` on the session's engine **outside any sandbox**, as the user, with the env's vars (so `AWS_CONFIG_FILE` points at the generated config) and a 5-minute timeout; output is streamed into the card (secret-scrubbed). With `device_code: true` the card shows the verification URL and code parsed from output (AWS prints both) — used automatically when the engine is a remote node or headless.
- After the command exits, `check` reruns; on success the env returns to `ok`, the card says so, and a `environments.changed@1` `LoginState` event fires so the agent's next tool call just works.
- **AWS SSO cache grant.** For `aws sso login --sso-session <S>` the materializer computes the token cache file name — `sha1(<S>)` hex for `sso-session` profiles (`sha1(start_url)` for legacy profiles) — and adds `~/.aws/sso/cache/<sha1>.json` (readwrite) plus `~/.aws/cli/cache/` (readwrite) to the guard profile automatically, so other SSO orgs' tokens stay unreadable. Bare and guard-off sessions simply share the user's `~/.aws` caches.

### 16.3 Contract additions
- Tool `env_login({ env: string, login: string, reason?: string })` → `{ requested: bool, card_id: string }` (HUMAN_ONLY request; never runs the command).
- RPC `run_environment_login` (`EnvironmentsApi`): `{ "name": "acme-prod", "login": "corp-sso", "session": "<uuid>" }` → `{ "state": "ok"|"expired"|"unknown", "output_tail": string, "device": { "url": string, "code": string } | null }` — owner press required (`human_press`).
- RPC `check_environment_logins`: `{ "name": "acme-prod" }` → `{ "logins": [{ "name": string, "state": "ok"|"expired"|"unknown"|"running", "checked_at_ms": i64 | null, "detail": string }] }`.
- `ActiveEnvSummary` gains `needs_login: bool`; `EnvironmentSummary` gains `needs_login: bool`.
- UI: env chip turns amber with **Sign in** when `needs_login`; detail page Composition shows a **Sign-ins** group with state + Sign in button; chat `EnvLoginCard` (from `env_login`) with Sign in, live output tail, device URL/code, final state.
- Skill: compose procedure adds a `login` for every SSO-backed profile set (one per `sso-session`), with a `check` per env.

### 16.4 Lane E (follow-up, after A1/A2/C land)
Owns: `crates/environments/**` (login model, checker, cache-grant computation, `env_login` tool, the two RPCs), `crates/desktop/ui/src/components/environments/**` (amber chip, Sign-ins group, `EnvLoginCard`), `crates/desktop/ui/src/components/chat/MessageTool.tsx`, `crates/environments/ENVIRONMENTS_SKILL.md` (login section).


## 17. Edge cases — exhaustive coverage (owner ruling 2026-12-03)

The owner ruled that every case below ships in this build, and the branch is **not merged to main until the owner has tested it**. Each item has a spec and a verification; "Lane" names the follow-up lane that builds it (§18).

### 17.1 Guard-mode holes (theuth's in-process tools bypass the OS sandbox)
| # | Case | Spec | Verify | Lane |
|---|---|---|---|---|
| H1 | Built-in file tools (`read_file`, `write_file`, `edit`, `grep`, `glob`, `list_dir`, `move_text`, `copy_text`, `clip`, `indent`, `doc_attach`, `show{path}`, `show_file`, `code_*`, `project_profile`) run in the daemon | In a guarded session `ToolRegistry` resolves every path argument (realpath, after `~` expansion, following symlinks) and checks it with `environments::explain(Path{write})` against the merged grants + implicit grants (cwd, config dir, toolchain preset); deny returns `denied by environment <name>: <rule>`; grep/glob results outside grants are filtered, not errored | unit tests per tool; e2e: guarded `read_file ~/.aws/credentials` → denied | F |
| H2 | Daemon-side network (`http_request`, `read_url`, `scrape_url`, `crawl`, `map_site`, `search_web`, `search_x`, `site_*`, `browser_*`, `computer_open{url}`, MCP remote/HTTP servers) | Guarded: URL host checked with host rules before the request; `browser_*` navigations and subresource requests filtered through the session proxy (set the headless browser's proxy per guarded session); `search_web/search_x` allowed only if the env grants the search provider hosts (shown in explain) | e2e: guarded `http_request http://example.org` → denied unless granted | F |
| H3 | Shared MCP servers carry host credentials | Guarded sessions see ONLY MCP servers listed in their envs; those run as per-(env) instances spawned through SpawnWrap (sandboxed, env vars + config dir applied); global instances are hidden. Unguarded sessions with an env: listed servers unhidden as today | e2e: guarded session tool list lacks unlisted MCP; listed MCP process is a guard-exec child | F |
| H4 | `computer_*`, `applescript`, `shortcuts`, `powershell`, `sandbox_*`, `node_shell`, `send` to owner terminals, `spawn_subagent` on another node | Guarded: these are denied unless policy `allow_host_automation: true` (new policy bool, default false); subagents inherit guard (cannot drop it); remote-node spawns refused for guarded sessions unless the env is also active there (§17.4 M3) | unit tests on registry gate | F |
| H5 | Python runtime / monty | Monty has no FS or network: no change; document | — | — |

### 17.2 Things that break in guard mode without defaults
| # | Case | Spec | Lane |
|---|---|---|---|
| B1 | Toolchain caches | Built-in preset `toolchain-caches` (rw): `~/.cache`, `~/Library/Caches`, `~/.npm`, `~/.bun/install/cache`, `~/.cargo/registry`, `~/.cargo/git`, `~/.rustup` (r), `~/go/pkg/mod`, `~/.terraform.d/plugin-cache`, `~/.local/share/uv`, `~/.cache/uv`, `~/.gradle/caches`, `~/.m2/repository`, `$TMPDIR`; on by default in new envs (`policy.presets: [toolchain-caches]`), removable | G |
| B2 | Keychain-backed creds | `path`-like grant `kind: keychain` (macOS: allow securityd/SecurityServer Mach lookups; Linux: secret-service D-Bus socket); marked high-risk in UI; skill prefers vault refs | G |
| B3 | ssh-agent / hardware keys | Grant `kind: socket, path: $SSH_AUTH_SOCK` (or explicit path) → nono UnixSocketCapability connect; touch prompts are the user's (documented) | G |
| B4 | Proxy-ignoring clients (ssh, psql, mysql, redis, raw TCP, gRPC/Java) | Host rules with explicit port + exact IP/CIDR compile to kernel-level direct allows (Seatbelt `remote ip`, Landlock NetPort); exact hostnames with port resolve at materialize time and on refresh (TTL) to IP allows; SOCKS5 offered via ALL_PROXY for the rest | G |
| B5 | Localhost services | `host: localhost:PORT` / `127.0.0.1:PORT` rules → direct loopback allow; `bind` permission for dev servers via policy `allow_listen: [ports]`; docker.sock only via explicit socket grant (UI: "equivalent to root") | G |
| B6 | Tailscale / VPN / split DNS | 100.64.0.0/10 and fd7a:115c:a1e0::/48 classified private (denied unless listed); proxy uses the system resolver so split DNS works; explain() names the matched default rule | G |
| B7 | Corp CA bundles, upstream proxy | Read grants auto-added for paths in AWS_CA_BUNDLE, SSL_CERT_FILE, SSL_CERT_DIR, REQUESTS_CA_BUNDLE, NODE_EXTRA_CA_CERTS, CURL_CA_BUNDLE when present in the env; session proxy chains to `policy.upstream_proxy` (or the daemon's HTTPS_PROXY) | G |
| B8 | Symlinked dotfiles, git worktrees | All grants and denials canonicalized (realpath) at spawn; the repo grant adds `git rev-parse --git-common-dir` (read-write for `objects/`, `refs/`, `logs/`, `worktrees/<name>/`) so worktrees work | G |
| B9 | Shells/editors expecting HOME | Guarded HOME stays the real path string but only granted subpaths are readable; write grants for `~/.zsh_history`-style files are not added (history off: HISTFILE=/dev/null) | G |

### 17.3 Authentication & interaction
| # | Case | Spec | Lane |
|---|---|---|---|
| A1 | Browser/device SSO | §16 | E |
| A2 | Interactive prompts (MFA TOTP for `mfa_serial` assume-role, key passphrases, `op` biometric) | `login` runs in a visible PTY (show_pty tile on the user's press) when `interactive: true` (new field, default true for commands without `--use-device-code`); output scrubbed; theuth never types into it | E |
| A3 | Expiry mid-job | `check` also reports expiry when derivable (AWS SSO cache `expiresAt`, STS `Expiration`, kube token exp); chip shows remaining time; `env_test`/agents get `expires_in_s` in `get_session_environments`; skill: check before long jobs | E |
| A4 | Login on a remote engine | Device-code mode automatically when the engine has no display or is not the device the user is on | E |

### 17.4 Lifecycle, people, mesh
| # | Case | Spec | Lane |
|---|---|---|---|
| L1 | Editing an approved env | Envs carry `revision: u64` and `approved_revision`; sessions pin the approved revision's content (snapshot under `environments/.approved/<name>.<rev>.yaml`); an edit creates a draft; approving rematerializes every live session using it | H |
| L2 | Two active envs collide | Kubeconfigs merged (contexts/users/clusters union; name clash → error), AWS config/credentials files merged by profile (clash → error), plain var clash → error shown on the toggle and refuses activation; path/host grants union for guard; per-call credentials isolated per env under `<config_dir>/envs/<name>/`; `rules` = strictest among the env(s) each call USES (§26) | H |
| L3 | Unattended routines/schedules | Schedule front matter `environments: [..]`; activation at run start; envs with `ask_all` or any `login` that fails check → run aborts with a message_user notice (note: under §26 per-call scoping, `ask_all` would still block any call in the routine that actually uses the env since no human can approve unattended runs, so schedules still reject `ask_all` upfront); never blocks | H |
| L4 | Session moves engine (181) | On move, active envs rematerialize on the new engine; missing paths/logins fail closed and show in Checks; guard re-applied | H |
| L5 | Toggle off kills watched terminals | Off asks when env-bound PTYs/jobs run: "Turn off now (stops N) / after current job"; "after" defers until jobs finish | H |
| L6 | Approval fatigue under ask_all | ApprovalCard: "Allow `<command prefix>` in <env> for 1 h" → per-session, per-env allow pattern (exact prefix match on argv, never for destructive risk); listed and revocable on the detail page | H |
| L7 | Secrets surfacing later (kubectl get secret, export-credentials) | Scrubber also learns: values of env vars named like secrets in tool output lines `KEY=VALUE`, base64-decoded Kubernetes `data:` values when output is a k8s Secret manifest, and STS `SecretAccessKey/SessionToken` JSON fields; skill forbids dumping secrets; ask_all on prod | H |
| L8 | Crash cleanup | Session config dirs under `<runtime>/env/` reaped on engine start for sessions not active; per-env MCP instances and proxies torn down on session end | H |
| L9 | Windows / iOS engines | Guard refuses with a clear error; host-tier envs work on Windows; iOS engine: envs UI read-only, toggle forwards to the owner engine | H |

### 17.5 Verification (owner test readiness)
Lane I builds: (1) `crates/guard/tests/e2e_macos.rs` (`#[ignore]`, run explicitly) exercising each H/B case with a fake HOME (denied credential read → EPERM, IMDS connect denied, granted host allowed, worktree git commit works, cache preset lets `cargo --version`/`npm config get cache` run, localhost:PORT allowed, Tailscale range denied); (2) registry tests for H1–H4; (3) an owner test runbook note `docs/design/232-environments-test-plan.md` with one cell per case and expected output.

## 18. Second-wave lanes (after A1, A2, B, C land; ownership fixed by the orchestrator from the landed file layout)
- **E** sign-in (§16, §17.3) · **F** guard holes (§17.1) · **G** guard defaults & network breadth (§17.2) · **H** lifecycle (§17.4) · **I** verification + test plan (§17.5).


## 19. Wave-2 contract (orchestrator, binding)

### 19.1 Model additions (Lane E writes them in `crates/environments/src/model.rs`; everyone codes against them)
```rust
// Primitive gains:
Login { name: String, command: String, #[serde(default)] check: Option<String>,
        #[serde(default)] device_code: bool, #[serde(default = "yes")] interactive: bool,
        #[serde(default)] grants: Vec<LoginGrant> },
Socket { path: String },          // unix socket connect grant, e.g. "$SSH_AUTH_SOCK", "/var/run/docker.sock"
Keychain {},                      // macOS securityd / Linux secret-service access (high risk)
// pub struct LoginGrant { pub glob: String, pub access: PathAccess }
// EnvPolicy gains (all #[serde(default)]):
pub presets: Vec<String>,               // default for NEW envs: ["toolchain-caches"]; known: "toolchain-caches"
pub allow_listen: Vec<u16>,             // ports guarded processes may bind on loopback
pub upstream_proxy: Option<String>,     // http://host:port the session proxy chains to
pub allow_host_automation: bool,        // §17.1 H4
// Environment gains: #[serde(default)] pub revision: u64, #[serde(default)] pub approved_revision: Option<u64>
// PrimitiveCounts gains login, socket, keychain; ActiveEnvSummary + EnvironmentSummary gain needs_login: bool,
//   ActiveEnvSummary gains login_expires_at_ms: Option<i64>
```

### 19.2 Hook additions (Lane F writes them in `crates/tools/src/spawn_wrap.rs`; defaults keep old code compiling)
```rust
// SessionOverlay gains (#[derive(Default)] already; constructors must use ..Default::default()):
pub path_grants: Vec<GuardPathGrant>,   // merged path grants + login grants + preset grants (expanded `~`)
pub host_rules: Vec<String>,            // merged raw host rules
pub allow_host_automation: bool,
// GuardProfile gains:
pub sockets: Vec<PathBuf>,
pub keychain: bool,
pub allow_listen: Vec<u16>,
pub upstream_proxy: Option<String>,
pub presets: Vec<String>,
```
Access checks used by in-daemon tools live in a new leaf crate **`crates/access-rules`** (Lane F creates it by MOVING the matcher out of `crates/environments/src/wildcard.rs`; environments re-exports it so its API is unchanged): `pub fn check_path(grants: &[GuardPathGrant-like], path: &Path, write: bool) -> Decision`, `pub fn check_host(rules: &[String], host: &str, port: Option<u16>) -> Decision`, `pub fn check_url(rules, url) -> Decision`, `Decision { allow: bool, rule: Option<String>, reason: String }`. `access-rules` depends on nothing in the workspace. Lane G switches `crates/guard/src/rules.rs` to it after F lands (wave 2b), keeping guard's DNS-rebinding layer.

### 19.3 Lane E (sign-in) exposes, for H to wire into plugin.rs in wave 2b
`crates/environments/src/login.rs`: `pub struct LoginRunner`, `pub async fn check_all(env: &Environment, overlay_env: &BTreeMap<String,String>) -> Vec<LoginState>`, `pub async fn run_login(env, login_name, session, engine_is_headless: bool, sink: impl Fn(String)) -> LoginOutcome`, `pub fn sso_cache_grants(env: &Environment, aws_config_text: &str) -> Vec<LoginGrant>` (sha1 of sso-session name / start_url), `pub fn parse_device_code(output: &str) -> Option<(String /*url*/, String /*code*/)>`. RPCs `run_environment_login`, `check_environment_logins` (§16.3) go in rpc.rs; tool `env_login` in tools.rs.

### 19.4 Ownership — wave 2a (parallel)
- **INT** (integration): root `Cargo.toml`, `crates/theuth/**`, `crates/agent/src/{store/contacts.rs,store/whiteboards.rs,store/projects.rs,session_read.rs,auto_archive.rs,graph/tests.rs,rpc_machines.rs,rpc_tooling.rs}`, `crates/{tui,slack,telegram,signal,rpc-compose}/**`, `crates/theuth/tests/fixtures/**`, `crates/desktop/ui/src/components/settings/registry.test.ts`.
- **E** (sign-in): `crates/environments/src/{model.rs,login.rs,tools.rs,rpc.rs}`, `crates/environments/ENVIRONMENTS_SKILL.md`, `crates/desktop/ui/src/components/environments/**`, `crates/desktop/ui/src/components/chat/MessageTool.tsx`.
- **F** (guard holes): new `crates/access-rules/**`; `crates/environments/src/{wildcard.rs,lib.rs,materialize.rs,plugin.rs}` (plugin.rs ONLY to populate the new SessionOverlay/GuardProfile fields and to switch to access-rules); `crates/tools/src/**` except `shell.rs`, `jobs.rs`, `pty.rs`, `approval.rs`; the crates implementing browser_* / read_url / scrape / crawl / search tools (F lists them before editing and edits nothing in environments' model/tools/rpc, guard, agent, desktop).
- **G** (guard defaults & network): `crates/guard/**` only.

### 19.5 Wave 2b (after 2a lands): **H** lifecycle (§17.4 incl. L6 allow-patterns in registry.rs + ApprovalCard.tsx, wiring E's login into plugin.rs), then **I** verification (§17.5).


## 20. Hierarchy and easy defaults (owner ruling 2026-12-03) — supersedes earlier defaults where they conflict

Principle from the owner: *if it makes life difficult it is worthless; control must be easy to use and to set up, or people ignore it.*

### 20.1 Machine root and parents
- Every engine has an implicit top environment **`machine`** (name reserved): everything on that computer. A bare session is a session in `machine`. Its inventory (credentials by kind: AWS profiles, kube contexts, SSH keys, gcloud/azure configs, docker/registry auths, git host tokens, env-var secrets in shell rc files, MCP servers) is produced by the discovery skill/agent and stored as `environments/machine.<engine>.inventory.yaml` (metadata only, no values); the UI shows it as the Machine environment.
- `Environment` gains `parent: String` (default `"machine"`). A child may only **narrow** its parent: every credential, path grant, host rule and MCP server it keeps must be present in the parent's effective set; policy can only get stricter (rules ≥ parent, fence ≥ parent). `env_put` rejects widening with a precise message; the viewer shows *inherited* vs *removed* per item.
- Creation flow: "New environment from <parent>" lists the parent's inventory grouped by kind, all ticked; the user unticks. Agents compose the same way (start from parent, remove).

### 20.2 Two dials, Open by default
`EnvPolicy.fence: open | standard | strict` (default **open**) replaces the user-facing `guard` switch:
- **open** — files: everything readable/writable as normal EXCEPT the credential locations the env does not keep (deny-list derived from the parent inventory's credential paths minus kept ones, plus the theuth data dir); network: unrestricted including LAN. Nothing else breaks (caches, git, npm, LAN, localhost all work). No proxy needed.
- **standard** — open's file rule; network via the session proxy: public internet allowed, private/LAN/Tailscale denied unless listed, cloud metadata (169.254.169.254, fd00:ec2::254) always denied.
- **strict** — allow-list: only listed paths (+ cwd/repo/git common dir, config dir, toolchain-caches preset) and listed hosts (§4 wildcards).
- Enforcement is automatic: any env that removes anything (credentials or fence ≥ standard) runs guarded; `guard` stays as an internal derived field (`off` only for `machine`). `rules` (ask_*) is independent.

### 20.3 Enforcement per OS
- macOS: open/standard = Seatbelt allow-default-style profile with explicit `deny file-read*/file-write*` on removed credential paths (+ keychain Mach services when keychain removed) — build via nono if its API supports denies, else a small direct Seatbelt profile path inside crates/guard (sandbox_init/sandbox-exec), documented.
- Linux: Landlock cannot deny under an allowed parent → open/standard use a mount namespace (bubblewrap-style: bind the real tree, mask removed files/dirs with empty tmpfs/`/dev/null` binds) via unprivileged userns; if userns is unavailable (Ubuntu AppArmor), fall back to strict-style Landlock allow-list computed as "home siblings except removed" and say so in Checks.
- In-daemon checks (§17.1 H1/H2) use the same effective sets (deny-list for open/standard, allow-list for strict).

### 20.4 Defaults review
Every §17.2 default must leave **open** fully working with zero configuration; standard must work for typical cloud/k8s work with zero host rules (public internet open); only strict needs lists. The skill and UI recommend: credentials-only (open) for most envs, standard for prod/root, strict only on request.

### 20.5 Lane
Built in wave 2b by **H** together with §17.4 (H owns model.rs/plugin.rs/materialize.rs then), with guard enforcement changes in crates/guard (H may edit crates/guard for §20.3 after G has landed).


## 21. Workspaces × Environments (agreed with the 233 Workspaces session, 2026-12-03)

**Split:** a Workspace decides what's in front of you (lens, design 233); an Environment decides what agents can touch (this design). Workspaces carry no enforcement. Symmetry: Main workspace (⌘1, synthesized) ⇄ Machine environment (synthesized). Ship as one release: 232 and 233 on separate branches, merged together after the owner tests both.

### 21.1 Resolution of a new session's environments
Precedence: **explicit session toggle > project default > workspace default > Machine**. One resolver owned by 233: `new_item_defaults(lens: Option<WorkspaceId>, project: Option<&str>) -> NewItemDefaults { project: Option<String>, environments: Vec<String> }`; this design supplies the project and workspace environment lookups it calls:
- `environments::project_environments(project) -> Vec<String>`
- `environments::workspace_environments(workspace_id) -> Vec<String>` (reads 233's `workspace_environments` table).
Subagents (local and remote) inherit the parent session's active set and may only narrow it; they never re-resolve. Surfaces without a lens (Slack/Telegram/Signal, A2A, routines, TUI/CLI, command mode, Main) resolve via the project only.

### 21.2 Storage (replicated, per-membership rows, like 0074_prompt_suffixes)
- `workspace_environments(id PK = "<ws>\u{1f}<env>", workspace_id, env, present, hlc)` — **owned by 233** (its migration, its Store::replicate_records attach).
- `project_environments(id PK = "<project>\u{1f}<env>", project, env, present, hlc)` — **owned by 232** (migration 0084 in crates/agent, attached in Store::replicate_records()).
- RPCs (232): `get_project_environments {project} -> {environments: string[]}`, `set_project_environments {project, env, on} -> {environments: string[]}` (owner press for `on: true`, as activation). 233 adds `get/set_workspace_environments {workspace, env, on}` with the same shapes.
- `acp::SessionMeta` gains `project: Option<String>` and `environments: Vec<String>` (shared change; 232 lane H owns it); `store.fork()` keeps the source session's environment set.

### 21.3 Fail closed on archive (supersedes 'fall back to bare')
`EnvStatus` gains `archived`. Archived environments cannot be activated or resolved as defaults. A live session whose active environment becomes archived (or deleted) is **paused**: every tool call is refused with `environment <name> is archived — re-activate it or pick another`, and the chip shows that with two buttons; it never widens to Machine. Routines naming an archived environment skip the fire with a reason (message_user). Archiving a workspace (233) only *offers* to archive environments used solely by it; archiving a project offers the same for its project_environments.

### 21.4 Agent context line
Derived from the **session**, never from the UI's active lens: `project: <p> · environments: <a, b> (fence open|standard|strict, rules …)` plus provenance `created in lens <name>` when known. Injected into the session's per-turn context by lane H.

### 21.5 Unfiled creation is a security prerequisite
Every creation path that drops `project` would silently run in Machine once project defaults exist. 233 fixes the list (note/notebook/whiteboard chats, terminal composer, plain routines ignoring `project:` without `agent:`, doc_create/notebook_create, remote subagents' SessionMeta). Until a path is fixed it inherits the creating session's environments where one exists.

### 21.6 Hooks
Environments' registered hooks live in `tools::spawn_wrap` (`install_env_overlay` / `env_overlay()`); 233's `is_project_archived` hook follows `register_label_source`. No cross-crate dependency is added in either direction.


## 22. Several environments per workspace/project (owner, 2026-12-03)
A workspace (or project) commonly needs several environments for one rollout (dev, staging, prod). Membership rows carry a mode:
- `workspace_environments` and `project_environments` gain `mode TEXT` (nullable — replica record tables carry no NOT NULL/UNIQUE/CHECK/FK constraints, see replica/src/apply.rs and 0074_prompt_suffixes.sql; every reader treats NULL as `on`, the RPC validates `on|available`) — `on` = switched on in every new session; `available` = pinned at the top of the + sheet and offered as one-tap chips, off until pressed.
- `NewItemDefaults` gains `available: Vec<String>`; RPC `set_*_environments` takes `mode: "on"|"available"` (absent = on); `get_*` returns `[{env, mode}]`.
- Several active environments merge per §5/§17.4 L2 and §26: guard fence unions session-wide, while **approval rules and credentials apply per call** ONLY to calls that use each environment's resources (`env: ["prod"]` on `shell`/`start`/`show_pty`, `prod`'s MCP servers, `prod`'s granted paths/hosts, or `env_*` tools acting on `prod`). Activating `prod` (`ask_all`) alongside `dev` (`normal`) no longer forces approvals on unrelated local commands or `dev` calls. Pinning `prod` as `available` or using per-environment child sessions remains useful when you want a narrower session-wide guard fence or extra friction before enabling `prod`.
- Precedence unchanged; for a session that has both a project and a workspace default, the sets union (on ∪ on, available ∪ available, on wins over available).


## 23. Wave-2b contract (orchestrator, binding) — lanes H-core, H-guard, H-ui

### 23.1 Model (H-core, `crates/environments/src/model.rs`)
- `Environment.parent: String` (serde default `"machine"`); `EnvStatus` gains `Archived`; `EnvPolicy.fence: Fence` with `enum Fence { #[default] Open, Standard, Strict }` (snake_case). `guard` becomes derived: `machine` → off; any env that drops a credential or has fence ≥ standard → sandboxed (the stored field is ignored for enforcement; kept for back-compat).
- `EnvironmentSummary` / `ActiveEnvSummary` gain `parent: String`, `fence: Fence`, `archived: bool`, `paused: bool` (session-level: active env archived/deleted).
- Inventory: `MachineInventory { engine: String, scanned_at_ms: i64, items: Vec<InventoryItem> }`, `InventoryItem { kind: String /*aws_profile|kube_context|ssh_key|gcloud_config|azure|docker_auth|git_host|env_secret|mcp_server|other*/, name: String, detail: String, paths: Vec<String> }`, stored `environments/machine.<engine>.inventory.yaml` (metadata only).

### 23.2 RPCs (H-core implements; H-ui calls)
| Method | Request | Response |
|---|---|---|
| `get_machine_inventory` | `{}` | `MachineInventory` |
| `put_machine_inventory` | `{ "inventory": MachineInventory }` | `MachineInventory` (also tool `env_inventory_put`, Mutating) |
| `archive_environment` / `unarchive_environment` | `{ "name" }` | `Environment` |
| `get_project_environments` | `{ "project" }` | `{ "environments": [{ "env", "mode": "on"\|"available" }] }` |
| `set_project_environments` | `{ "project", "env", "on": bool, "mode"?: "on"\|"available" }` | same as get (owner press for on) |
| `add_env_allow_pattern` | `{ "session", "env", "prefix", "ttl_secs" }` | `{ "id", "expires_at_ms" }` |
| `list_env_allow_patterns` | `{ "session" }` | `[{ "id", "env", "prefix", "expires_at_ms" }]` |
| `revoke_env_allow_pattern` | `{ "session", "id" }` | `{ "revoked": bool }` |
| `set_session_environments` (extended) | adds `"when"?: "now"\|"after_jobs"` | adds `"pending_off": string[]`, `"running_jobs": { "<env>": number }` |
| `get_session_environments` (extended) | — | adds `pending_off`, `running_jobs`, `available: string[]` |
Allow-pattern rule: exact argv-prefix match on shell/start commands, never for Destructive risk, max ttl 1 h, per session+env, in memory + persisted per session; consulted by the ask_all/ask_writes gate in `ToolRegistry`.

### 23.3 Guard hooks (H-guard owns `crates/tools/src/spawn_wrap.rs` and `crates/access-rules/**`)
- `GuardProfile` gains `fence: String` ("open"|"standard"|"strict"), `deny_paths: Vec<PathBuf>` (credential locations to deny in open/standard; H-core computes = parent inventory credential paths + `access_rules::credential_paths()` minus kept grants, plus theuth data dir).
- `access_rules::credential_paths() -> Vec<String>`: the known credential locations (AWS, gcloud, azure, kube, ssh private keys, docker config, gh hosts, git-credentials, netrc, npmrc, pypirc, cargo credentials, terraform credentials, pulumi, pgpass, my.cnf, vault-token, op, wrangler, vercel, fly, doctl, hcloud, argocd, rclone, s3cfg, mc), from the skill catalog.
- `access_rules` gains `Fence` evaluation: `check_host_fenced(fence, rules, host, port)`: open → allow all; standard → public allow, private/LAN/tailnet deny unless listed, metadata always deny; strict → rules only.
- `SpawnWrap` gains defaulted `fn proxy_url(&self, session) -> Option<String>` (exists, guard must implement) and `fn relays(&self, session) -> Vec<RelayInfo>` with `RelayInfo { target: String /*host:port*/, local_port: u16 }`: for fence ≥ standard, every host rule with an explicit port gets a theuth loopback relay (127.0.0.1:N → exact target, resolved and re-checked per connection); sandboxed processes get only `localhost:N` allowed, which makes exact-host enforcement real on macOS; `explain()` reports the relay port. Env var exported per relay: `THEUTH_RELAY_<HOST_UPPER_SNAKE>_<PORT>=127.0.0.1:N`.

### 23.4 Ownership
- **H-core**: `crates/environments/**` (incl. skill), `crates/agent/**`, `crates/acp/**` (SessionMeta), `crates/schedule/**`, `crates/secrets/**` (L7), `crates/tools/src/{registry.rs,approval.rs}`.
- **H-guard**: `crates/guard/**`, `crates/access-rules/**`, `crates/tools/src/spawn_wrap.rs`.
- **H-ui**: `crates/desktop/ui/src/components/environments/**`, `crates/desktop/ui/src/components/chat/{ApprovalCard.tsx,ToolRunCard.tsx}`, the project settings/detail component that shows a project's fields (H-ui locates it; edits only there for the project default-environments picker).


## 24. Access requests — agents discover what exists and ask for it (owner, 2026-12-03)

An agent working inside an environment must be able to see, by metadata only, what exists outside it and ask for it with one press.

### 24.1 Discovery tool (ReadOnly, never returns values)
`env_search_access({ query?: string, kinds?: string[] })` → `[{ kind, name, detail, source, where, in_session: bool }]`:
- `kind`: `vault_secret | external_secret | aws_profile | kube_context | ssh_key | gcloud_config | azure | docker_auth | git_host | env_secret | mcp_server | host | path | environment`.
- `source`: `vault` (secret_list: name, note, updated), `aws/<conn>`, `bw/<conn>` (secret_external_list: names/places), `inventory` (Machine inventory items), `mcp` (configured servers), `environment` (other approved envs: name, title, what they contain by counts).
- `where`: which envs/parents already contain it (`machine`, `work-aws`, …) — tells the agent and the user how far up the chain the grant must go.
- Policy `EnvPolicy.discoverable: bool` (default true). When false the tool returns only items already in the session. Machine-level secrets' notes are shown; values never.

### 24.2 Request tool
`env_request_access({ env?: string, items: [{ kind, name }], reason: string, scope?: "env" | "session" })` (Mutating, never self-approving) → `{ request_id, status: "pending" }`:
- Creates an **access request**: the env (default: the session's single active env, else required), the concrete primitives each item would add (secret ref, file/profile in the generated aws/kube config, mcp server, host/path rule), and the chain levels that must widen when the item is outside a narrowed parent (e.g. "adds to work-aws and to its child prod-readonly").
- Dedupes: an identical pending request returns the existing id.
- Shows as (a) a card in the session and (b) an **attention inbox** item (same request; resolving either resolves both).

### 24.3 One-press resolution
Card/inbox buttons: **Add to <env>** (primary — writes a new revision of the env and every parent level listed, approved by this press, rematerializes live sessions; the agent gets an `environments.changed@1 AccessGranted` event and its next tool call works), **This session only** (ephemeral overlay grant for this session, ends with the session or toggle-off), **Deny** (agent receives `denied` with the user's optional note). Never more than one press. Only a human press resolves; the double may not.
- RPCs: `list_access_requests { session?: string, status?: "pending"|"all" } -> AccessRequest[]`, `resolve_access_request { id, decision: "add"|"session"|"deny", note?: string } -> AccessRequest` (human press).
- `AccessRequest { id, session, env, items: [{kind, name, detail}], adds: [Primitive], widens: string[], reason, scope, status: "pending"|"added"|"session"|"denied", created_ms, resolved_ms? }`, stored replicated (one row per request).

### 24.4 Skill
When a command fails for lack of access, the agent calls env_search_access, then env_request_access with a one-line reason; it never asks the user to paste a secret and never tries to read credential files directly.

### 24.5 Lane J (after H-core lands): environments tools/rpc/store for requests + ephemeral session grants; UI `AccessRequestCard` in chat + attention inbox item (reuse the app's existing approval/attention item pattern); skill section.


## 25. Per-machine environments (owner ruling 2026-12-04) — supersedes §3 / D4 mesh replication

Owner ruling: *"environments will by definition be only on one machine"* — the `machine` root is that computer, so definitions, credentials, paths, and inventories belong to one machine.

- **No mesh replication of definitions, approved snapshots, or access requests:** `EnvStore` keeps the exact same on-disk layout under `<data_dir>/environments/` (`<name>.yaml`, `approved/<name>.<rev>.yaml`, `access-requests/`, `.allow-patterns/`), but `EnvStore::mirror_specs` returns empty and `replica::files::mirror_at` is no longer spawned for environments.
- **Replicated default names resolved per machine:** `project_environments` and `workspace_environments` remain replicated SQLite tables (they store only names + modes). At resolution time (`resolve_environment_defaults_with_skipped` / `NewItemDefaults.skipped_environments`), any default naming an environment not defined on THIS machine is skipped and reported (not an error). Explicit session toggles are never skipped — activating a missing environment pauses the session fail-closed.
- **Session moves fail closed (§17.4 L4):** Moving a session whose active environment does not exist on the destination engine pauses the session fail-closed with reason `environment <name> is not defined on <machine>` (never widens to `machine`).
- **Remote control & UI:** Environments RPCs (`list`/`get`/`put`/`approve`/`archive`/`unarchive`/`delete`/`test`/`explain`/`get_machine_inventory`/`put_machine_inventory`/`check_environment_logins`/`run_environment_login`/`list_access_requests`/`resolve_access_request`/`extend_session_environment`) are allowlisted in `SETTINGS_FORWARDABLE` with `needs_press` on press-gated mutations. Settings › Security › Environments has `scope: 'machine'`, `copyable: false`, `copyNote: "Environments belong to one machine."`; the Settings tab, detail page, and Machine page target the machine picker's selected engine via `MachineScope`, while the composer `+` sheet and active chips are session-scoped and list environments of the session's owner engine.


## 26. Decision 2026-12-04 (owner) — Per-Call Attribution & Credential Scoping

Owner decision: an environment's approval rules (`policy.rules`) and credentials (`var`, `secret`, `file`, `socket`) apply **ONLY to tool calls that use that environment's resources** — never globally to every action in the chat. For shells and PTYs, the owner chose **explicit per command**.

### 26.1 Attribution
A tool call **USES** active environment `E` when any of the following holds:
1. **MCP:** it calls an MCP server listed in `E`'s `mcp` primitives (or `source_add` referencing that server).
2. **Files:** it is a file/path tool (`read_file`, `write_file`, `edit`, `list_dir`, `grep`, `glob`, `move_text`, `copy_text`, `clip`, `indent`, `doc_attach`, `doc_export`, `doc_read`, `doc_read_attachment`, `artifact_read`, `show`, `show_file`, `show_diff`, `code_*`, `project_profile`, `source_add`, `page_preview`, `send_message`/`message_user` `files`, `doc_create`, `computer_clipboard_write`, `wb_place`/`wb_update` image paths) whose target path matches one of `E`'s explicit path grants (`path` + `login.grants` + `sso_cache_grants`, excluding ambient presets like `toolchain-caches` and `cwd`).
3. **Network:** it is a network tool (`http_request`, `read_url`, `scrape_url`, `crawl`, `map_site`, `site_routes`, `site_learn`, `site_call`, `source_add`, `computer_open`, `desktop_handoff`, `show_web`, `browser_open`, `browser_tabs`, `browser_run`, `search_web`, `search_x`, `wb_place`/`wb_update` web URLs) whose target host/URL matches `E`'s **positive allow** host rules (never deny-only rules).
4. **Processes & PTYs (explicit per command):** it is `shell`, `start`, or `show_pty` whose optional `env` parameter names `E` (accepts an array of environment names `["prod"]` or a single string `"prod"`, while keeping legacy `{"K": "V"}` variable maps working); or `send`/`screen`/`wait` targeting a PTY started with `E`.
5. **Environments' own tools:** `env_login`, `env_test`, `env_get`, `env_put`, `env_draft`, `env_request`, or `env_request_access` acting on `E`.

A call may use multiple active environments; otherwise it uses none.

### 26.2 Approval Rules & Wire Payload
- Strictest `policy.rules` among the env(s) the call uses wins (`read_only > ask_all > ask_writes > normal`). `read_only` denies `Mutating+` calls using that env; `ask_all` asks on any non-loop-local call using that env (including reads even when combined with a `read_only` env); `ask_writes` asks on `Mutating+` calls using that env.
- Calls using **no** active environment follow only the session's normal approval settings (`approvals: false` ⇒ no ask).
- Env asks still work with approvals off, are never answered by the double, deny when the owner is absent, and consult per-`(session, env)` L6 allow patterns for calls using that env.
- Wire: `AlwaysAskWhy::Environment` keeps `name: String` (primary/strictest env for compatibility) and adds `envs: Vec<String>` (all active envs used by the call).

### 26.3 Per-Call Credentials & Isolated Materialization
- Each active env `E` materializes its files into `<runtime>/env/<session>/envs/<E>/` (no loose credential files at `<runtime>/env/<session>/`).
- `var`, `secret`, `file`, and `socket` primitives of `E` are injected **only** into processes spawned by calls that name `E` in `env` and into `E`'s per-env MCP instances. Default `shell`/`start`/`show_pty` spawns receive no environment credentials.
- Naming an environment not active in the session returns a clear tool error listing the active environments (without raising an approval card).
- A PTY started with `env` keeps those credentials for its lifetime; a PTY started without `env` never receives them.
- Subagents inherit the parent's active environments as before; the same per-call attribution applies inside the child.

### 26.4 Out of Scope (Next Question for Owner)
- **Guard confinement remains session-wide:** the OS sandbox fence (`open` | `standard` | `strict`), guarded-session MCP server visibility filtering, and guarded-session host/path denials remain session-wide (with per-call scoping applied to `sockets` and unrequested `<config_dir>/envs/<name>/` directories). **Decision 2026-12-04 (owner):** guard confinement stays session-wide — "if the environment is sensitive enough to completely sandbox it, then it should confine the whole chat." Approval rules and credentials remain per call.
