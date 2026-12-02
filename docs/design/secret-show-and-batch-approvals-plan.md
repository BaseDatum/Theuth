# Secret Display Cards (`secret_show`) & Batched Secret-Read Approvals — Implementation Plan

- **Worktree / branch**: `/Users/sky/Develop/skymoore/theuth-wt-secret-show` (`feat/secret-show-batch`)
- **Approved UI mock**: `docs/mocks/secret-cards-mock.html`
- **Scope**:
  - **Feature A (`secret_show`)**: An agent tool that presents a secret card to the owner by reference (vault `NAME[:-N]`, `aws/CONN/NAME[#key]`, or `bw/CONN/ITEM-ID[#field]` with optional `fields` for Bitwarden logins) without ever returning the value or its length to the agent. Values are fetched on demand from the engine via an owner-only RPC at reveal/copy/TOTP time, never persisted in transcript/session DBs, and never sent to Slack/Telegram/Signal.
  - **Feature B (Batched secret-read approvals)**: Coalesces rapid secret-read approval prompts (vault `{{secret:NAME}}` placeholders, external secret reads, and `secret_show`) arriving within a configurable idle/cap window (default 5 s after last arrival, capped at 30 s) into a single desktop card with per-secret chips, call breakdown across main session + subagents, selective approve/deny, and an optional per-session remember toggle.

---

## 1. Where Things Live Today

### 1.1 Local Secret Vault & Placeholder Expansion
- **Vault implementation & scrubbing**: `crates/secrets/src/vault.rs`
  - `PLACEHOLDER` / `placeholder_re()` (L56–63): regex matching both external (`{{secret:<backend>/<conn>/<ref>[#<key>][:-N]}}`) and local (`{{secret:<name>[:-N]}}`) placeholders.
  - `Vault::get(&self, name: &str, back: u8) -> Option<Zeroizing<String>>` (L825), `Vault::list(&self) -> Vec<SecretInfo>` (L844, filters out names containing `/`), `Vault::info_of(&self, name: &str)` (L854), `Vault::expires_ms(&self, name: &str)` (L894), `lookup(...)` (L1483).
  - `Vault::expand(&self, args)` / `Vault::expand_with(&self, args, fetched)` (L1058–1115).
  - `Vault::copy_source_allowed(&self, name: &str) -> Result<(), String>` (L1121–1131): refuses reserved/backend rows containing `/` (`mesh/*`, `oauth/*`, `share/*`, `plugins/*`) and Send link/password secrets (`is_send_link`, L1135–1150).
  - `Vault::remember_external`, `Vault::redact`, `Vault::redact_value` (L1156–1200); `MIN_REDACT = 8` (L47).
- **Process-global secrets hook in `tools`**: `crates/tools/src/secrets.rs`
  - Trait `tools::secrets::Secrets` (L162–217): `expand`, `expand_with`, `external_access`, `resolve_external`, `redact`, `redact_value`, `redact_spans`, `max_literal_len`, `sealed`.
  - Free functions `mentions`, `expand`, `expand_with`, `external_access`, `resolve_external`, `redact`, `redact_output`, `always_ask_key`, `ask_keys`, `seed_ask` (L81–342).
  - Implementations: `secrets::external::Hook` (`crates/secrets/src/external.rs:828, 914`) wrapped by `secrets::seal::GatedHook` (`crates/secrets/src/seal.rs:896, 920`) installed at startup by `SecretsPlugin::start` (`crates/secrets/src/lib.rs:1243–1260`).
- **Existing local `secret_*` tools**: `crates/secrets/src/tools.rs`
  - `register(reg, vault, actor, timeout)` (L43–85) registers `secret_list`, `secret_request`, `secret_request_form`, `secret_capture`, `secret_restore`, `secret_delete` and `PROMPT` (L27–38).
  - Builtin categorization: `crates/tools/src/builtins.rs` (prefix `"secret_"` maps to category `"secrets"`, L553) and `crates/tools/src/categories.rs:299` (`"secrets"` → `"secrets"`). Any new `secret_*` tool automatically lands in the `secrets` category.

### 1.2 External Secret Managers (Design 221) & Owner-Press RPCs
- **Backend trait & ref parsing**: `crates/secrets/src/external.rs`
  - `ExternalBackend` trait (L30–133): `backend()`, `conn()`, `status()`, `describe(&ExtRef) -> ExtEntry`, `get(&ExtRef) -> (Zeroizing<String>, ExtVersion)`, `lock()`, etc.
  - `ExtRef` (L224), `ExtEntry` (L340: `r#ref`, `name`, `kind`, `keys`, `place`, `versions`), `parse_ref` (L753), `parse_bare` (L774).
  - `Hook::external_access(&self, tool, args)` (L930–974): maps `secret_*` tools by tool name and other tools by `external_placeholders(args)` to `Vec<ExternalAccess>`.
- **External tools**: `crates/secrets/src/tools_external.rs`
  - `ExtCx` (L34–120: `open`, `conn`, `bounded`), `DescribeTool`, `ImportTool`, etc.
- **Bitwarden TOTP generation**: `crates/secrets-bitwarden/src/fields.rs:146–151`
  - `BwKey::Totp` calls `bitwarden_vault::generate_totp(seed, now)` and returns `Zeroizing::new(code.code)` (seed stays on the engine unless `expose_totp_seed` is enabled and `#totp-seed` is explicitly requested).
- **Owner-press RPCs & security guards**: `crates/secrets/src/rpc.rs`
  - Trait `CredentialsApi` (L26–291), `#[rpc_core_macros::rpc_descriptors(owner = "secrets", descriptors = rpc_descriptors, audience = "owner")]`, composed via `secrets::rpc_module` (`crates/theuth/src/main.rs:2422`) and re-exported in `crates/rpc-compose/src/api/clients.rs:46`.
  - `human_press(ext: &Extensions) -> bool` (L385–388): checks `ext.get::<rpc_core::RpcPeer>().is_some_and(|p| p.guest().is_none() && !p.is_internal() && !p.is_closed())`. Internal peers (MCP console, ACP agent half, TUI, forwarded mesh calls) and share guests return `false`.
  - `confirm_loosening(approval, press, loosens, tool, args)` (L393–420): if `!press && loosens`, fails closed when `approval` is `None`, otherwise raises a human-only approval via `tools::approval::ask_human_only_on`.
  - `always_asks(backend, conn, dir)` (L430–440): fails closed (`true`) when `ToolRegistry` is missing or errors.
  - `reveal_external_secret` RPC (L162–163, L961–970) → `reveal(...)` (L1202–1242): enforces `press == true`, `ConnSettings.allow_reveal == true`, fetches via `b.get(&r)` under `timeout_secs`, records `Audit(...)`, never logs value or length.
  - Mesh forwarding guard: `crates/agent/src/rpc_machines.rs:507–541` (`needs_press`, `forwardable`, `call_one`) blocks forwarded mesh calls from invoking press-only operations.
- **UI reveal & clipboard auto-clear**:
  - `crates/desktop/ui/src/components/library/secrets/Reveal.tsx` (`Reveal`, `REVEAL_MS = 30_000`): calls `api.reveal_external_secret(...)` directly (never TanStack Query), holds value only in component `useState`, drops on timer/Hide/unmount.
  - `crates/desktop/ui/src/lib/secret-clipboard.ts` (`copySecret(text, ms)`): writes to clipboard and clears after `ms` only if unchanged (`pasteboard_change_count` / `pasteboard_clear_if` on macOS; `readText` compare elsewhere; no-op clear on iOS to avoid system Paste prompt).

### 1.3 Tool-Call Approvals: Raising, Transport, Answering & Double
- **Policy gate & expansion**: `crates/tools/src/registry.rs`
  - `ToolRegistry::effective` (L2024–2060): checks `capped`, `human_only`, `always`, `owner_absent`; escalates `mentions` (local secret placeholders) to `PolicyAction::Ask`; enforces `human_only || always` even when `tools.approvals: false`.
  - `ToolRegistry::external_always` (L1633–1653) & `forced` (L1658–1670): evaluates `secrets::external_access(name, args)` against `tools.always_ask` + session/ancestor `always_ask_session` (`secret:<backend>/<conn>:<dir>`).
  - `invoke(...)` (L3918–4025): runs `tool.approval_preview`, constructs `RequestApproval`, asks `Approval` actor (`RequestHumanOnly` or `RequestApproval`), suspends execution gate while waiting; only after `Decision::Allow` runs `secrets::resolve_external` and `secrets::expand_with`, then `secrets::redact_output` (L4103).
- **Approval actor & wire events**: `crates/tools/src/approval.rs`
  - `Approval` actor (`tools::APPROVAL_ACTOR`), `ApprovalId(Uuid)`, `Decision::{Allow, Deny}`, `AlwaysAskWhy`.
  - `ApprovalRequested` (L76–103, topic `"tools.approval-requested"` v1, `public` in `wire_exposure.txt:227`) and `ApprovalResolved` (L163–173, topic `"tools.approval-resolved"` v1).
  - Messages: `RequestApproval`, `RequestHumanOnly`, `Resolve`, `ResolveBy`, `Dismiss`, `PendingApprovals`, `HonourAnswer`, `ForgetSession`.
  - Journal durability: writes `QuestionRow` (`QuestionKind::Approval`) and `WaitRow` (`WaitKind::Question`) before publishing `ApprovalRequested`.
- **Reconnect snapshot**: `crates/rpc-compose/src/api/contracts.rs:99–120`
  - `PendingPrompts { approvals, asks, secrets }` sent first on `subscribe_events` (`rpc.stream@1`).
- **Answering RPC**: `crates/tasks/src/rpc_hub.rs:16–66`
  - `TasksHubApi::resolve_approval(&self, ext, id: ApprovalId, decision: Decision) -> RpcResult<bool>`: routes foreign questions via `tasks::rpc_support::route_question`, sends `Resolve { id, decision }` to `tools::APPROVAL_ACTOR`, records `ActivityKind::ApprovalResolved`.
- **Double agent**: `crates/double/src/actor.rs:955–993`
  - `Double::handle(ApprovalRequested)` skips `m.human_only || m.always_ask || !self.cfg.capture.approvals`.

### 1.4 Desktop Approval Cards & Stores
- **Stores**:
  - `crates/desktop/ui/src/store/approvals.ts`: `createPending` Zustand store factories (`useApprovals`, `useAsks`, `useSecretRequests`) with `pending`, `resolved`, `arrived`, `add`, `resolve`, `replace`, `withdraw`.
  - `crates/desktop/ui/src/store/sessions.ts:1365–1383`: `dispatch` handles `PendingPrompts`, `tools.approval-requested@1`, `tools.approval-resolved@1`, `secrets.events@1` (`SecretRequested` / `SecretResolved`).
- **Components rendering approvals**:
  - `crates/desktop/ui/src/components/chat/ApprovalCard.tsx`: `ApprovalCard` (renders `DoubleCard`, `DoubleChip`, `always ask` badge, `describe(tool, args)`, Allow/Deny calling `api.resolve_approval`) and `ApprovalsSheet` (drawer listing all pending approvals across sessions).
  - `crates/desktop/ui/src/components/chat/rows.ts` (`buildRows`) & `crates/desktop/ui/src/components/chat/Transcript.tsx:225–228, 320–323, 792–809`: attaches pending prompts (including subagents via `children`) to unfinished tool rows or appends loose prompts (`PromptCard` in `Message.tsx:308–328`).
  - `crates/desktop/ui/src/components/chat/floating/FloatingComposerDock.tsx:104, 172–179`: floats the active session's waiting `ApprovalCard` above the composer dock.
  - `crates/desktop/ui/src/components/chat/ComposerMeta.tsx:229`: approval shield indicator and jump-to-card action.

### 1.5 Emitting Custom Cards from a Tool
Two established patterns exist in the repo:
1. **Interactive prompt card backed by `SecretsEvent`** (e.g. `secret_request`): `SecretsActor` publishes `SecretsEvent::Requested` / `Resolved` on `secrets.events` (marked in `SecretsEvent::DROP` so plugins never see it); UI renders `SecretRequestCard` (`crates/desktop/ui/src/components/chat/SecretRequestCard.tsx`) while the call is pending.
2. **Deliverable transcript card backed by tool call + owner-only RPC** (e.g. `share_publish` → `SharePublishCard.tsx` + `PasswordOnce.tsx`, `desktop_handoff` → `DesktopHandoffCard.tsx`):
   - Tool completes and returns a non-secret receipt (no secret value in `ToolOutput.content` or `structured` — the session DB only stores the receipt).
   - Tool name is listed in `DELIVERABLE_TOOLS` in `crates/desktop/ui/src/components/chat/ToolRunCard.tsx:36` so it is never folded into collapsed tool runs.
   - `MessageTool` (`crates/desktop/ui/src/components/chat/MessageTool.tsx:100–130`) dispatches on `tool.name` to render the custom card component, which fetches sensitive data on demand via an owner-only RPC (`human_press`-gated, never cached in TanStack Query).
   - **`secret_show` uses Pattern 2 for the chat card + a `SecretsEvent::Shown` bus notification (dropped from plugin exposure) for Slack/Telegram/Signal "open the app" notices.**

### 1.6 Settings Plumbing
- **Secrets settings (D20 pattern)**:
  - `crates/secrets/src/settings.rs`: `ConnSettings`, `ExternalSettings`, `loosens(key, old, new)`, `set<T>`, `Validate`, plus exhaustive round-trip test `every_setting_round_trips_and_classifies_loosening` (L276).
  - `crates/secrets/src/lib.rs:74–98`: `SecretsConfig` (`key_store`, `tools`, `request_timeout_secs`, `external`, `connections`).
  - `crates/secrets/src/connections.rs:926–984`: `SetSetting` / `GetExternalSettings` persist to `<data_dir>/config.yaml` via `runtime::write_nested_config_value`.
  - `crates/secrets/src/rpc.rs:879–904, 1170–1199`: `get_external_settings`, `set_external_setting`, `set_connection_setting` call `set_setting` which gates loosenings with `confirm_loosening` + `human_press(ext)`.
- **Desktop Settings UI**:
  - `Settings › Security › Secrets`: `crates/desktop/ui/src/components/settings/categories/security.tsx:15` → `SettingsTab.tsx` → `ExternalSettingsPanel` (`ConnSettings.tsx:106–119`). Note `crates/desktop/ui/src/components/settings/registry.test.ts:44` asserts `required.methods` for `external-secrets`!
  - `Settings › Agent › Approvals`: `crates/desktop/ui/src/components/settings/categories/agent.tsx:18` → `Approvals.tsx`.

### 1.7 Slack / Telegram / Signal Rendering of Secret Cards
- Shared plain/markdown notice builders: `crates/chat-common/src/lib.rs:28–49` (`secret_notice`, `external_secret_notice`, `unlock_notice`).
- Channel subscribers to `secrets::SecretsEvent`:
  - `crates/slack/src/channel.rs:530, 1926–1988`: routes external secret requests and unlock cards strictly to the owner DM (`identity.owner_dm`), never a shared channel thread.
  - `crates/telegram/src/channel.rs:490, 2552–2586`: routes `SecretsEvent::Requested` / `UnlockRequested` strictly to `self.owner()` DM.
  - `crates/signal/src/channel.rs:655, 1724–1755`: routes strictly to `self.owner`.

### 1.8 Wire Snapshots, Exposure Guard & TypeScript Codegen
- **OpenRPC & wire fixtures**:
  - `crates/theuth/src/main.rs:2527` (`export_bindings` unit test) writes `bindings/openrpc.json`, `bindings/methods.json`, `bindings/surface-catalog.json`, `bindings/surface-catalog-compact.txt`, `bindings/client-auxiliary.json`.
  - `just wire-schema` runs `cargo test -p theuth --bin t --quiet export_bindings`.
  - `just wire-schema-accept` copies those generated files into `crates/theuth/tests/fixtures/wire/` (verified by `crates/theuth/tests/wire_schema_snapshot.rs`).
- **Plugin wire exposure snapshot & sensitive-field lint**:
  - `crates/theuth/tests/wire_exposure.rs` checks every public event schema against `SENSITIVE` property-name segments (`key`, `token`, `secret`, `password`, `code`, …) and compares against `crates/theuth/tests/wire_exposure.txt`.
  - Rewritten after review via `UPDATE_WIRE_EXPOSURE=1 cargo test -p theuth --test wire_exposure`.
  - Sensitive events must be listed in `WireEvent::DROP`; intentional non-value metadata fields on public events must be listed in `WireEvent::REVIEWED_PUBLIC`.
- **Desktop TypeScript bindings**:
  - `just ts-desktop` runs `just wire-schema`, then `cd crates/desktop/ui && bun run wire:generate` (`scripts/generate-wire.mjs`), and copies `bindings/typescript/*` + catalog files into `crates/desktop/ui/src/rpc/bindings/`.

---

## 2. Parallel Implementation Plan (3 File-Disjoint Lanes)

### 2.1 Shared Interface Contracts (Frozen Before Parallel Build)

All 3 lanes build concurrently against this exact wire contract.

#### A. New/Updated Wire Types & Events

1. **`tools::secrets::SecretSourceKind`** (`crates/tools/src/secrets.rs`):
   ```json
   "vault" | "bw" | "aws" | "external"
   ```
2. **`tools::secrets::SecretReadRef`** (`crates/tools/src/secrets.rs`):
   ```json
   {
     "id": "vault:prod-db.admin.password",
     "label": "prod-db.admin.password",
     "source": "vault",
     "conn": null
   }
   ```
   - `id`: canonical dedup key — `"vault:<name>"` (version suffix stripped for chip grouping), `"aws/<conn>/<name>"`, or `"bw/<conn>/<item-id>"`.
   - `label`: human chip label — `<name>` for vault, `"aws/<conn>/<name>"` for AWS, `"bw · <item_name>"` (fallback `"bw/<conn>/<short-id>"`) for Bitwarden.
   - `source`: `"vault" | "bw" | "aws" | "external"`.
   - `conn`: optional connection name (`null` for vault).
   - Never carries a value or length.
3. **Additive fields on `tools::approval::ApprovalRequested`** (`tools.approval-requested@1`):
   ```json
   {
     "type": "ApprovalRequested",
     "id": "<uuid>",
     "session": "<uuid>",
     "tool": "shell",
     "args": { "...": "..." },
     "risk": "mutating",
     "human_only": false,
     "always_ask": true,
     "always_ask_why": { "kind": "entries", "entries": ["secret:bw/vw:read"] },
     "secret_reads": [
       { "id": "bw/vw/3f1c...a92", "label": "bw · GitHub — CI bot", "source": "bw", "conn": "vw" }
     ],
     "root_session": "<uuid-or-null>",
     "deadline_ms": 1796226000000
   }
   ```
   - All three new fields have `#[serde(default, skip_serializing_if = ...)]` for full backwards compatibility.
   - `ApprovalRequested::REVIEWED_PUBLIC` declares `&["ApprovalRequested.secret_reads"]` so `wire_exposure` passes after review.
   - `ApprovalResolved` gains `#[serde(default, skip_serializing_if = "Option::is_none")] pub reason: Option<String>` (e.g. `"excluded by owner"`).
4. **New `SecretsEvent::Shown` variant** (`secrets.events@1`, added to `SecretsEvent::DROP`):
   ```json
   {
     "type": "SecretShown",
     "id": "<card-uuid>",
     "session": "<session-uuid>",
     "title": "prod-db.admin.password",
     "source_label": "Vault · v3",
     "reason": "Step 3 of 5: paste at psql prompt",
     "expires_ms": 1796226600000
   }
   ```
   - Metadata only; never includes values or lengths; listed in `SecretsEvent::DROP` so external plugins never see it.
5. **`secret_show` tool args & receipt**:
   - **Args**:
     ```json
     {
       "ref": "bw/vw/3f1c-...",
       "reason": "Sign-in: use these on the GitHub tab, then the 6-digit code when asked.",
       "fields": ["username", "password", "totp"]
     }
     ```
     (`fields` is optional; valid only for bare Bitwarden items `bw/<conn>/<item-id>` without `#key`; allowed values: `username`, `password`, `totp`, `notes`, `uri`, `field:<name>`; rejects `totp-seed`.)
   - **Text receipt returned to the model** (persisted in transcript; zero values, zero lengths):
     ```text
     Shown secret card for GitHub — CI bot (Bitwarden · vw) — expires in 10m; the value was not returned to you. [secret_show:<card-uuid>]
     ```
     Desktop parses `[secret_show:<uuid>]` from `tool.result.output` to fetch card metadata via `secret_show_card(card_id)` (and falls back cleanly to an expired card stub constructed from `tool.args` after engine restart when the in-memory grant is gone).

#### B. New RPC Methods (Exact Names & JSON Shapes)

| Method | Owner Trait / Crate | Extensions / Auth | Params (positional) | Result JSON |
|---|---|---|---|---|
| `secret_show_card` | `CredentialsApi` (`secrets`) | owner audience | `[card_id: string]` | `SecretShowCardView \| null` |
| `secret_show_reveal` | `CredentialsApi` (`secrets`) | `with_extensions`, **`human_press(ext)` REQUIRED** | `[card_id: string, field: string \| null, purpose: "reveal" \| "copy" \| "totp"]` | `SecretShowReveal` |
| `get_secret_ux_settings` | `CredentialsApi` (`secrets`) | owner audience | `[]` | `SecretUxSettings` |
| `set_secret_ux_setting` | `CredentialsApi` (`secrets`) | `with_extensions`, **`confirm_loosening` + `human_press(ext)`** | `[key: string, value: any]` | `()` |
| `resolve_approval_batch` | `TasksHubApi` (`tasks`) | `with_extensions`, **`human_press(ext)` REQUIRED when `session_allow != null` or any target is `human_only`** | `[decisions: ApprovalBatchDecision[], session_allow: SessionSecretAllow \| null]` | `ApprovalBatchResult` |

Detailed JSON payloads:
- **`SecretShowCardView`**:
  ```json
  {
    "id": "<card-uuid>",
    "session": "<session-uuid>",
    "title": "GitHub — CI bot",
    "subtitle": "bw/vw/3f1c…a92 · login",
    "source_kind": "bw",
    "source_badge": "Bitwarden · vw",
    "reason": "Sign-in: use these on the GitHub tab, then the 6-digit code when asked.",
    "fields": [
      { "key": "username", "label": "Username", "kind": "plain" },
      { "key": "password", "label": "Password", "kind": "secret" },
      { "key": "totp", "label": "TOTP", "kind": "totp" }
    ],
    "created_ms": 1796226000000,
    "expires_ms": 1796226600000,
    "expired": false,
    "approved_by_you": true,
    "allow_reveal": true,
    "reveal_timeout_secs": 15,
    "clipboard_clear_secs": 30
  }
  ```
- **`SecretShowReveal`**:
  ```json
  {
    "value": "<plaintext-only-on-owner-press>",
    "totp": { "period_secs": 30, "remaining_secs": 24 }
  }
  ```
  (`totp` is `null` for non-TOTP fields; `value` is never logged, never cached in TanStack Query, and zeroized on drop in Rust.)
- **`SecretUxSettings`**:
  ```json
  {
    "allow_vault_show": true,
    "reveal_timeout_secs": 15,
    "clipboard_clear_secs": 30,
    "card_ttl_secs": 600,
    "batch_approvals_enabled": true,
    "batch_idle_secs": 5,
    "batch_max_secs": 30,
    "allow_session_remember": true
  }
  ```
- **`ApprovalBatchDecision` / `SessionSecretAllow` / `ApprovalBatchResult`**:
  ```json
  // decisions[i]
  { "id": "<approval-uuid>", "decision": "allow" | "deny", "reason": "excluded by owner" | null }
  // session_allow (optional)
  { "root_session": "<session-uuid>", "secret_ids": ["vault:prod-db.admin.password", "bw/vw/3f1c..."] }
  // result
  { "resolved": ["<uuid>"], "already_resolved": ["<uuid>"], "remembered_secrets": 2 }
  ```

---

### 2.2 Lane 1 — Rust Engine (`tools`, `secrets`, `tasks`, `double`, `agent` forwarding guard)

**Files to create/modify**:
1. **`crates/tools/src/secrets.rs`**
   - Add `SecretSourceKind`, `SecretReadRef`.
   - Add default trait method `Secrets::secret_reads(&self, _tool: &str, _args: &serde_json::Value) -> Vec<SecretReadRef>` and module helper `pub fn secret_reads(tool: &str, args: &serde_json::Value) -> Vec<SecretReadRef>`.
2. **`crates/tools/src/approval.rs`**
   - Add `secret_reads: Vec<SecretReadRef>`, `root_session: Option<SessionId>`, `deadline_ms: Option<u64>` to `ApprovalRequested` (all `#[serde(default, skip_serializing_if = ...)]`) and `secret_reads`, `root_session` to `RequestApproval`.
   - Add `const REVIEWED_PUBLIC: &'static [&'static str] = &["ApprovalRequested.secret_reads"];` on `impl wire::WireEvent for ApprovalRequested`.
   - Add `reason: Option<String>` to `Resolve` (or add `ResolveWithReason { id, decision, reason }`), `Verdict::Decided(Decision, Option<String>)`, and `ApprovalResolved { ..., reason: Option<String> }`.
   - Add `IsHumanOnly(ApprovalId) -> Option<bool>` query message on `Approval` so `resolve_approval_batch` can check whether any target requires `human_press(ext)`.
3. **`crates/tools/src/registry.rs`**
   - Add `session_secret_allow: HashMap<SessionId, HashSet<String>>` to `ToolRegistry` (in-memory only, cleared on session forget/restart) and `AllowSecretsForSession { root_session: SessionId, secret_ids: Vec<String> }` actor message.
   - Add `root_session_of(&self, id: SessionId) -> SessionId` walking `self.parents`.
   - Add `secret_reads_for(&self, tool: &DynTool, name: &str, args: &serde_json::Value) -> Vec<SecretReadRef>` calling `crate::secrets::secret_reads(name, args)` when `tool.consumes_secrets() || name.starts_with("secret_")`.
   - Update `effective(...)` & `external_always(...)`:
     - Any non-empty `secret_reads` raises `action = action.max(PolicyAction::Ask)` (making `secret_show` go through the exact same gate as `{{secret:...}}` reads).
     - If EVERY `SecretReadRef.id` in `secret_reads` is present in `session_secret_allow` for `session` or any ancestor (via `self.parents`), waive the secret-read escalation and waive `Direction::Read` external always-ask entries for those connections. **Never** waive `Direction::Write`, `Direction::Delete`, `Direction::Send`, `ConfigWrite`, `McpAdmin`, or `human_only`!
   - Populate `RequestApproval.secret_reads` and `RequestApproval.root_session` in `invoke` (`Card` struct carries `secret_reads` & `root_session`) and `ExternalApproval`.
   - Include `r.reason` in denial error string when `r.decision == Decision::Deny`: `format!("{}: denied by user ({reason})", spec.name)`.
4. **`crates/secrets/src/settings.rs`**
   - Add `SecretUxSettings` (`allow_vault_show`, `reveal_timeout_secs`, `clipboard_clear_secs`, `card_ttl_secs`, `batch_approvals_enabled`, `batch_idle_secs`, `batch_max_secs`, `allow_session_remember`) with safe defaults (`true, 15, 30, 600, true, 5, 30, true`).
   - Implement `Validate` (bounds: `reveal_timeout_secs` 5..=120, `clipboard_clear_secs` 5..=300, `card_ttl_secs` 30..=3600, `batch_idle_secs` 0..=30, `batch_max_secs` 5..=120, `batch_max_secs >= batch_idle_secs`).
   - Update `loosens(...)`: turning on `allow_vault_show` or `allow_session_remember`, or increasing `reveal_timeout_secs`, `clipboard_clear_secs`, `card_ttl_secs` is a loosening; tightening is never gated.
   - Add `SecretUxSettings` table to `every_setting_round_trips_and_classifies_loosening`.
5. **`crates/secrets/src/tools_show.rs`** (NEW)
   - Implement `SecretShowTool` (`NAME = "secret_show"`, `RISK = Risk::ReadOnly`, `CONSUMES_SECRETS = false`, `CREDENTIALED = true`).
   - Argument validation:
     - Vault ref (`NAME` or `NAME:-N`): MUST pass `vault.copy_source_allowed(name)` (rejecting `/` backend rows & Send secrets) and exist & be unexpired in `vault.list()` / `vault.expires_ms()`.
     - External ref (`parse_bare(&a.r#ref)`): rejects `totp-seed`; checks connection exists and is ready/unlocked (triggers unlock card if locked via `ExtCx::conn`); calls `b.describe(&r)` (metadata only, never `b.get`!). For Bitwarden `fields`: validates each requested field against `entry.keys`; if omitted on a bare login item, defaults to `["username", "password", "totp"]` intersected with `entry.keys`.
   - Creates in-memory `ShowGrant` on `SecretsActor` (TTL = `ux.card_ttl_secs`), publishes `SecretsEvent::Shown`, audits `"shown card <short_id> for <ref>"` (no value/length), returns receipt with `[secret_show:<card_id>]`.
6. **`crates/secrets/src/tools.rs`**, **`crates/secrets/src/lib.rs`**, **`crates/secrets/src/connections.rs`**
   - Register `SecretShowTool` in `tools::register` and mention `secret_show` in `PROMPT`.
   - Add `pub ux: settings::SecretUxSettings` (`#[serde(default)]`) to `SecretsConfig` (persisted under `secrets.ux` in `config.yaml`).
   - Add `SecretsEvent::Shown` variant and add `"SecretShown"` to `SecretsEvent::DROP`.
   - Add in-memory `show_grants: HashMap<Uuid, ShowGrant>` + eviction on expiry + actor messages `CreateShowGrant`, `GetShowCard`, `RevealShowCard`, `GetSecretUxSettings`, `SetSecretUxSetting` on `SecretsActor`.
7. **`crates/secrets/src/external.rs`** & **`crates/secrets/src/seal.rs`**
   - In `Hook::external_access`: add `"secret_show" => vec![by_ref("ref", Direction::Read)]`.
   - Implement `Secrets::secret_reads` on `Hook` (parsing local placeholders + external placeholders + bare refs for `secret_show`, `secret_external_import`, `secret_external_describe`, `secret_send_create`; deduplicating by `id`).
   - Forward `secret_reads` in `GatedHook` (`crates/secrets/src/seal.rs`).
8. **`crates/secrets/src/rpc.rs`**
   - Add `secret_show_card`, `secret_show_reveal`, `get_secret_ux_settings`, `set_secret_ux_setting` to `CredentialsApi` and `CredentialsApiServer for Server`.
   - `secret_show_reveal`:
     - **Fail closed** if `!human_press(ext)` → `UNAUTHORIZED`.
     - **Fail closed** if `SecretsActor` or `ToolRegistry` is unavailable.
     - Verify `ShowGrant` exists, is unexpired, and requested `field` is in `grant.fields`.
     - For vault target: re-check `vault.copy_source_allowed(&name)` + `ux.allow_vault_show` + vault seal state + expiry.
     - For external target: check `ConnSettings.allow_reveal` + fetch via `b.get(&r)` under `timeout_secs`.
     - For `totp` field: compute `period_secs = 30`, `remaining_secs = 30 - (now_secs % 30)` (or read period from `bitwarden_vault` if surfaced; see Risks).
     - Record `Audit(...)` with card id, ref, and purpose — NEVER value or length.
   - `set_secret_ux_setting`: classify with `dry_run: true`, enforce `confirm_loosening(approval_actor().as_ref(), human_press(ext), loosens, "secrets.setting", ...)`, then commit and audit.
9. **`crates/tasks/src/rpc_hub.rs`**
   - Add `resolve_approval_batch(&self, ext, decisions, session_allow)` to `TasksHubApi`.
   - Enforce `human_press(ext)` if `session_allow.is_some()` OR any decision targets a `human_only` approval; fail closed if `session_allow.is_some()` and `SecretsActor` reports `allow_session_remember == false` or `SecretsActor`/`ToolRegistry` is missing.
   - Apply `AllowSecretsForSession` to `ToolRegistry` first (when `session_allow` is `Some`), then resolve each decision (routing remote questions via `route_question` when needed) and record activity.
10. **`crates/double/src/actor.rs`**
    - In `Double::handle(ApprovalRequested)`: add `|| !m.secret_reads.is_empty()` to the early-return guard at L961 so the double never predicts or auto-answers secret reads.
11. **`crates/agent/src/rpc_machines.rs`**
    - Confirm `secret_show_reveal`, `resolve_approval_batch`, and `set_secret_ux_setting` are NOT in `forwardable(...)` (or explicitly return `true` in `needs_press`), so remote mesh peers cannot bypass local press checks.

---

### 2.3 Lane 2 — Chat Channels (`chat-common`, `slack`, `telegram`, `signal`)

**100% file-disjoint from Lane 1 & Lane 3.** Depends only on the `SecretsEvent::Shown` contract above.

**Files to modify**:
1. **`crates/chat-common/src/lib.rs`**
   - Add `pub fn secret_shown_notice(title: &str, source: &str) -> String`:
     `"theuth is showing secret `{title}` ({source}). Open the desktop or mobile app to view or copy it — secret values are never sent to this chat."`
2. **`crates/slack/src/channel.rs`**
   - Handle `Event::Secret(secrets::SecretsEvent::Shown { title, source_label, .. })` right beside `UnlockRequested` (L1971–1988): post `secret_shown_notice(&title, &source_label)` strictly to `identity.owner_dm` (never a shared thread, respecting `self.approvals == ApprovalsScope::All` or owner DM routing); add unit test verifying no value and owner-DM-only delivery.
3. **`crates/telegram/src/channel.rs`**
   - Handle `secrets::SecretsEvent::Shown { title, source_label, .. }` in `Event::Secret` match (L2552–2586): send `secret_shown_notice(&title, &source_label)` strictly to `self.owner()`; add unit test.
4. **`crates/signal/src/channel.rs`**
   - Handle `secrets::SecretsEvent::Shown { title, source_label, .. }` in `Event::Secret` match (L1724–1755): send plain-text `secret_shown_notice(&title, &source_label)` strictly to `self.owner`; add unit test.

---

### 2.4 Lane 3 — Desktop & Mobile UI (`crates/desktop/ui/**`)

**100% file-disjoint from Lane 1 & Lane 2.** Uses `src/lib/secret-show-wire.ts` (matching the repo's `element-form-wire.ts` pattern) so it compiles and tests independently before `just ts-desktop` runs.

**Files to create/modify**:
1. **`crates/desktop/ui/src/lib/secret-show-wire.ts`** (NEW)
   - Contract types (`SecretReadRef`, `SecretShowCardView`, `SecretShowReveal`, `SecretUxSettings`, `ApprovalBatchDecision`, `SessionSecretAllow`, `ApprovalBatchResult`) and typed RPC helpers calling the underlying JSON-RPC client (`secret_show_card`, `secret_show_reveal`, `get_secret_ux_settings`, `set_secret_ux_setting`, `resolve_approval_batch`) + receipt parser `parseSecretShowReceipt(output: string): string | null`.
2. **`crates/desktop/ui/src/store/secret-batch.ts`** & **`secret-batch.test.ts`** (NEW)
   - Pure batch-grouping engine over `ApprovalRequested[]` + `arrived: Map<string, number>` + `SecretUxSettings`:
     - Groups pending approvals with `secret_reads.length > 0` by `root_session ?? resolveRoot(session, children)`.
     - Maintains per-root batch window: `openedAt`, `lastArrivedAt`, `closesAt = Math.min(lastArrivedAt + batch_idle_secs * 1000, openedAt + batch_max_secs * 1000)`.
     - **Sealing (TOCTOU protection)**: once `now >= closesAt`, the batch's `ids` set freezes; any subsequent secret-read approval opens a new batch bucket rather than mutating a card the user is about to click.
     - Computes distinct secret chips (`{ id, label, source, conn, count }`), per-call eligibility (`willRun = call.secret_reads.every(s => selected.has(s.id))`), and `useSecretApprovalBatches(session, children)` hook with a 1 s countdown ticker while any batch is still collecting.
3. **`crates/desktop/ui/src/components/chat/SecretShowCard.tsx`** & **`SecretShowCard.test.ts`** (NEW)
   - Matches `docs/mocks/secret-cards-mock.html` Section 1:
     - Header with icon, title, subtitle, and source badge (`Vault · vN` purple, `Bitwarden · <conn>` blue, `AWS · <conn>` orange).
     - Reason callout box (`tool.args.reason`).
     - Field rows:
       - **Secret fields**: fixed-width bullet mask (`••••••••••••••••`, NEVER proportional to value length!), `Reveal` button (hidden on mobile via `isMobile()` so phones are copy-only!), `Copy` button.
       - Reveal calls `secret_show_reveal(cardId, field.key, 'reveal')` directly into component `useState` (never TanStack Query), auto re-hides after `reveal_timeout_secs` (default 15 s) and clears state on Hide/unmount/expiry.
       - Copy calls `secret_show_reveal(cardId, field.key, 'copy')` → `copySecret(val, clipboard_clear_secs * 1000)` (default 30 s) → toast `"Copied — clipboard clears in N s"`; never renders plaintext in DOM on copy.
       - **Plain fields** (e.g. Bitwarden `username`): `Reveal`/`Copy` or owner-fetched on demand via `secret_show_reveal(cardId, 'username', 'reveal')` (never in transcript!).
       - **Live TOTP field**: SVG countdown ring (`stroke-dashoffset`, turns red when `< 6 s`), formatted `NNN NNN` code fetched via `secret_show_reveal(cardId, 'totp', 'totp')`, automatically refreshes at window rollover while revealed & card unexpired, plus `Copy`.
     - Expiry progress bar + `"🔒 The agent never sees this value"` + `"Card expires in mm:ss"` footer.
     - Expired state (when `now >= expires_ms` or engine returns `null`/expired after restart): dimmed card (`opacity-55`), disabled `Expired` button, `"Hidden after 10 min — value never kept in the transcript"`, and `"↻ Ask to show again"` button that dispatches a chat message asking the agent to re-show the ref.
4. **`crates/desktop/ui/src/components/chat/BatchApprovalCard.tsx`** & **`BatchApprovalCard.test.ts`** (NEW)
   - Matches `docs/mocks/secret-cards-mock.html` Section 2:
     - Live `"Collecting — N reads from M agents … · window closes in K s"` banner with pulsing amber dot while `!sealed`.
     - Header `"Allow N secret reads?"`, session/subagent subtitle, and `double: none` badge.
     - Interactive secret chips with colored source dot (`#7c3aed` vault, `#175ddc` bw, `#c2410c` aws) + `×count`; clicking toggles exclusion (`line-through` / unchecked).
     - Calls list showing agent label (`main` or subagent name from `children`), `tool`, short `describe(tool, args)` summary, required secrets, and live `will run` (green) / `will be denied` (red, dimmed row).
     - Optional `"Don't ask again for these secrets this session"` checkbox (rendered only when `ux.allow_session_remember` is `true` and at least one secret is selected).
     - Action bar: `Deny all`, `Approve selected (k)` (primary when `0 < k < N`, disabled when `k === 0 || k === N`), `Approve all N` (primary when `k === N`).
     - Submits the **exact rendered approval IDs** via `resolve_approval_batch(decisions, sessionAllow)` with `reason: "excluded by owner"` on deselected calls.
5. **Wiring into chat & overlay surfaces**:
   - `crates/desktop/ui/src/components/chat/MessageTool.tsx`: render `<SecretShowCard tool={tool} session={session} />` when `tool.name === 'secret_show'`.
   - `crates/desktop/ui/src/components/chat/ToolRunCard.tsx`: add `secret_show: true` to `DELIVERABLE_TOOLS`.
   - `crates/desktop/ui/src/components/chat/rows.ts` & `crates/desktop/ui/src/components/chat/Transcript.tsx`: when a session tree has a secret-read batch (`batch.approvals.length >= 2`, or `>= 1` while collecting), collapse those `ApprovalRequested` prompts into one `Row` of kind `{ key: 'batch:...', batch }` rendered with `<BatchApprovalCard />`.
   - `crates/desktop/ui/src/components/chat/ApprovalCard.tsx` (`ApprovalsSheet`): render grouped secret-read batches as `<BatchApprovalCard />` instead of N separate cards.
   - `crates/desktop/ui/src/components/chat/floating/FloatingComposerDock.tsx`: render `<BatchApprovalCard />` when waiting approvals include a secret-read batch.
6. **Settings UI & query key**:
   - `crates/desktop/ui/src/lib/rpc.ts`: add `secretUxSettings: ['secret-ux-settings'] as const` to `queryKeys`.
   - `crates/desktop/ui/src/components/library/secrets/ConnSettings.tsx` & `SettingsTab.tsx`: add `"Secret display cards"` section (`allow_vault_show`, `reveal_timeout_secs`, `clipboard_clear_secs`, `card_ttl_secs`) and `"Batched secret-read approvals"` section (`batch_approvals_enabled`, `batch_idle_secs`, `batch_max_secs`, `allow_session_remember`) backed by `get_secret_ux_settings` / `set_secret_ux_setting` (note: keep `security.tsx`'s `required.methods` unchanged or update `registry.test.ts:44` deliberately).

---

## 3. Verification & Gate Commands per Lane

### Lane 1 — Rust Engine
```bash
# Targeted crate test suites
cargo test -p tools --lib -- approval:: registry:: secrets::
cargo test -p secrets --lib -- settings:: tools_show:: rpc:: external::
cargo test -p tasks --lib -- rpc_hub
cargo test -p double --lib -- actor::
cargo test -p agent --lib -- rpc_machines::
cargo clippy -p tools -p secrets -p tasks -p double --all-targets -- -D warnings
```

### Lane 2 — Chat Channels
```bash
cargo test -p chat-common --lib
cargo test -p slack --lib -- secret
cargo test -p telegram --lib -- secret
cargo test -p signal --lib -- secret
cargo clippy -p chat-common -p slack -p telegram -p signal --all-targets -- -D warnings
```

### Lane 3 — Desktop & Mobile UI
```bash
cd crates/desktop/ui
bunx tsc -b --noEmit
bunx vitest run \
  src/store/secret-batch.test.ts \
  src/components/chat/SecretShowCard.test.ts \
  src/components/chat/BatchApprovalCard.test.ts \
  src/components/chat/ApprovalCard.test.ts \
  src/components/chat/rows.test.ts \
  src/components/chat/ToolRunCard.test.ts \
  src/components/library/secrets/secrets.test.ts \
  src/components/settings/registry.test.ts
```

### Post-Merge Integration & Wire Snapshot Regeneration
```bash
# 1. Review and update plugin wire exposure snapshot (new SecretShown dropped + ApprovalRequested.secret_reads reviewed)
UPDATE_WIRE_EXPOSURE=1 cargo test -p theuth --test wire_exposure
git diff crates/theuth/tests/wire_exposure.txt

# 2. Regenerate OpenRPC + wire fixtures and accept baseline
just wire-schema-accept
cargo test -p theuth --test wire_schema_snapshot --test wire_exposure

# 3. Regenerate desktop TypeScript bindings and run full UI gate
just ts-desktop
just desktop-check
```

---

## 4. Risks & Open Questions

1. **Interaction of `"Don't ask again for these secrets this session"` with `Mutating` tools (`shell`) when `tools.approvals: true`**:
   - If a user approves a batch of `shell` calls using `prod-db.admin.password` and checks *"Don't ask again for these secrets this session"*, waiving only the secret-read gate means a subsequent `shell` call will *still* ask because `shell` is `Mutating` (unless `tools.approvals` is `false` for that chat). Conversely, waiving the entire tool call's approval would allow arbitrary `shell` commands that happen to include a remembered secret!
   - **Recommendation**: Waive ONLY the secret-read escalation (`mentions` and `secret:<backend>/<conn>:read` always-ask entries), and clarify in the checkbox tooltip/label that it waives the secret-read prompt (so `ReadOnly` tools, `secret_show`, and chats with `approvals: false` run without re-asking, while `Mutating`/`Destructive` tool policy remains intact). Confirm with owner if a different behavior is desired.
2. **Batching threshold for a single secret-read call (1 vs >= 2)**:
   - Waiting 5 s before rendering a single secret-read card would add latency when an agent only makes 1 call; showing the card immediately and upgrading in-place to `BatchApprovalCard` as soon as a 2nd secret-read approval arrives within `batch_idle_secs` gives 0 ms latency for 1 call and seamless batching for bursts. Confirm whether a single secret-read approval should also show the `BatchApprovalCard` layout (with the "Collecting…" bar for 5 s) or keep `ApprovalCard` until call #2 arrives.
3. **TOCTOU during active collection window**:
   - Even with exact-ID submission in `resolve_approval_batch`, a new call arriving 50 ms before the user clicks `Approve all N` could shift the count if the UI updates immediately under the cursor. **Mitigation**: once the user toggles any chip or clicks an action (or once `closesAt` elapses), seal the batch so late arrivals spill into a second batch rather than mutating the active card.
4. **Bitwarden custom TOTP periods (`!= 30 s`)**:
   - `ExternalBackend::get(&ExtRef)` currently returns `(Zeroizing<String>, ExtVersion)` — only the 6-digit code string, not `TotpResponse.period`. Standard TOTP is 30 s (`remaining = 30 - (now % 30)`). If Bitwarden items with 60 s or Steam TOTP seeds need exact countdown rings, `ExternalBackend` will need an optional `totp(&ExtRef) -> (Zeroizing<String>, u32)` method (defaulting to `get` + 30 s).
5. **Fixed bullet mask vs mock's `secret.length` mask**:
   - `docs/mocks/secret-cards-mock.html:118` uses `'•'.repeat(v.dataset.secret.length)`. To strictly obey *"never print a value or even its length in logs/results"*, `SecretShowCard` MUST use a fixed-width mask (`••••••••••••••••`) and never transmit or infer secret length prior to an owner `Reveal` press.
6. **Multi-engine / relayed sessions**:
   - `human_press(ext)` is `false` for calls forwarded over `theuth/rpc/1` (`rpc_machines.rs`). For a session owned by a remote engine, the desktop client already switches engine scope / talks directly to that engine's authenticated owner socket or relay link (where `human_press(ext)` is `true`). `secret_show_reveal` must target the owning engine directly (never forwarded engine-to-engine) and fail closed otherwise.
7. **TUI / Windows & macOS Companion parity**:
   - Internal peers (including TUI) fail `human_press(ext)`, so `secret_show_reveal` is desktop/mobile-app only by design. Companion apps (`crates/desktop/companion-windows`) and TUI continue to work with individual `ApprovalRequested` events because the engine still emits standard per-call `ApprovalRequested` events alongside the additive `secret_reads` metadata.
