# Wire lane notes (`rune-ui/tools/gen_wire.py`, `rune-ui/src/wire/**`)

## Crate dependencies
None added beyond what is already in `rune-ui/Cargo.toml`:
- `serde = { version = "1", features = ["derive"] }`
- `serde_json = "1"`

## Generated surface (`crate::wire`)
- `crate::wire::Method`:
  ```rust
  pub trait Method {
      const NAME: &'static str;
      type Params: Serialize;
      type Result: DeserializeOwned;
  }
  ```
- `crate::wire::IntOrString`: `#[serde(untagged)] pub enum IntOrString { Int(i64), Str(String) }` (used for JSON-RPC subscription IDs returned by `subscribe_events`, `subscribe_topics`, etc.).
- `crate::wire::methods::*`: 1,054 unit structs implementing `Method`, named UpperCamel of the OpenRPC method name (`new_session` → `NewSession`, `create_session` → `CreateSession`, `steer` → `Steer`, `load_session` → `LoadSession`, `subscribe_events` → `SubscribeEvents`, `subscribe_topics` → `SubscribeTopics`, `set_event_focus` → `SetEventFocus`, `list_models` → `ListModels`, `set_model` → `SetModel`, `list_sessions` → `ListSessions`, `cancel` → `Cancel`, `session_cost` → `SessionCost`).
- `crate::wire::types::*`: 1,636 unique Rust types split across 52 owner modules (`types/<owner>.rs`) and all re-exported from `crate::wire::types`. Full schema-key → Rust-name map is in `rune-ui/src/wire/NAMES.md`.
- `crate::wire::Event`: enum with 109 topic variants + `Event::Unknown(serde_json::Value)` (in `event.rs`, re-exported as `crate::wire::Event`).
  - Helpers: `ev.topic() -> Option<&'static str>`, `ev.as_agent() -> Option<&types::AgentEvent>`, `ev.as_stream_control() -> Option<&types::StreamControl>`.

## Important seam notes for other lanes

### For `rpc` lane
1. **Zero-arg methods (`Params = ()`)**: Methods with 0 parameters (`NewSession`, `ListSessions`, `Info`, etc.) have `type Params = ();` (the 0-tuple). Because `serde_json::to_value(())` produces `Value::Null`, and `jsonrpsee` expects `"params": []` (or omitted) rather than `"params": null`, `Rpc::call` / `Rpc::fire` should serialize `params` to `serde_json::Value` and replace `Value::Null` with `serde_json::json!([])` before sending.
2. **Positional optional params**: Methods with optional trailing params (e.g., `ListModels` has `Params = (Option<String>,)`, `SubscribeEvents` has `Params = (Option<SessionId>, Option<bool>)`, `Cancel` has `Params = (SessionId, Option<CancelScope>, Option<CancelReason>, Option<bool>)`) serialize `None` as `null` in the positional array, matching `crates/desktop/ui/src/rpc/client.ts` (`[session, descendants]`). Non-required params whose schema is already nullable are NOT double-wrapped (`Option<T>`, not `Option<Option<T>>`).
3. **Event deserialization (`Event`)**: `Event`'s custom `Deserialize` accepts BOTH:
   - Flat `subscribe_events` notifications: `{"type": "TurnStarted", ...}` / `{"type": "PendingPrompts", ...}` / `{"type": "Lagged", "count": 3}`
   - Enveloped `subscribe_topics` notifications: `{"topic": "agent.events", "version": 1, "event": {...}}`
   - Unknown topics, versions, or variants deserialize cleanly into `Event::Unknown(serde_json::Value)` (matching `x-theuth.delivery.unknownTopicVersionVariant = "ignore"`), never failing the stream.
   - For the 13 wire tags that collide across topics in legacy flat `subscribe_events` (e.g. `Changed`, `Progress`, `Connected`), candidates are tried in descending order of required field count so structured payloads match before unit-only variants.
4. **Subscription IDs**: `SubscribeEvents::Result` and `SubscribeTopics::Result` are `crate::wire::IntOrString` (matching `{"type": ["integer", "string"]}` in `openrpc-v1.json`).

### For `attach`, `composer`, `new-chat`, `pickers`, `meta` lanes
1. **`steer` `files` parameter**: `Steer::Params` is `(types::SessionId, String, Option<types::InputId>, Vec<String>, Option<types::Delivery>)` — `files` is `Vec<String>` (attachment paths/refs, not a struct type).
2. **`CreateSessionOptions`**: Lives in `types::CreateSessionOptions` (re-exported from `types/sessionsync.rs`) and derives `Default` (all 22 fields are `Option<T>` with `#[serde(default, skip_serializing_if = "Option::is_none")]`), so callers can construct it with `CreateSessionOptions { project: ..., model: ..., ..Default::default() }`.
3. **Shared primitive aliases**: `types::SessionId = String` and `types::InputId = String`.
4. **Receiver-schema defaults merged**: All 1,953 `.receiver.` schemas were merged into their `.output.` twins as `#[serde(default)]` or `#[serde(default = "default_...")]` attributes, so engine payloads that omit defaulted fields (such as `Loaded.kind`, `Loaded.retention`, `Loaded.harness_commands`, `ModelInfo.local`, `SessionSummary.archived`) deserialize cleanly into non-`Option` fields matching the TypeScript `.output.` contract.
5. **Deduplication & collision naming**:
   - Structurally identical schemas across scopes (verified by exact bisimulation) share one unprefixed type (`SessionId`, `ModelInfo`, `MemoryMode`, `CostBucket`, `SessionOpen`, `CompactStyle`, `ObservedMeta`).
   - True structural collisions across owners are prefixed with UpperCamel owner (`AgentCoverage` vs `RpcComposeCoverage`, `RosterCheck` vs `ScheduleCheck`, `PluginsCapabilities` vs `RpcCapabilities`), with `Input` suffix when an owner's input and output definitions differ (`AgentProfileInput` vs `AgentProfile`).
   - One schema named `Sync` (`method.knowledge.output.Sync`) was prefixed to `KnowledgeSync` so `use crate::wire::types::*;` never shadows `std::marker::Sync`.

## Decisions & open items
- `crates/desktop/ui/src/rpc/bindings/` is gitignored / generated at build time from `openrpc-v1.json` via `crates/desktop/ui/scripts/generate-wire.mjs` and `receive-adapters.mjs`, so cross-checking was done against `generate-wire.mjs`, `receive-adapters.mjs`, `crates/rpc-compose/src/api.rs`, and the UI callers (`Composer.tsx`, `ModelMenu.tsx`, `ComposerMeta.tsx`, `CostPill.tsx`, `lib/rpc.ts`, `rpc/client.ts`, `rpc/topics.ts`).
- `client-auxiliary.json` was not included because `CONTRACT.md` specifies `openrpc-v1.json` only; auxiliary schemas can be added trivially to `gen_wire.py` if a later surface needs them.
- Did not run `rustc`/`cargo` per hard rules; validated all 56 generated `.rs` files via `gen_wire.py`'s built-in Python static self-checker (balanced delimiters, 0 duplicate names, 0 prelude collisions, 0 unescaped Rust 2024 keywords, 0 invalid string escapes, 0 non-`Default` bare defaults, all referenced types and helper functions defined, all 138 JSON default literals valid).
