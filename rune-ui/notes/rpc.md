# `rpc` lane notes

## Files written
- `src/rpc/mod.rs` — module layout and public re-exports
- `src/rpc/client.rs` — `Rpc` (`Clone + Default` handle + background worker thread), `BlockingRpc` (synchronous client for `--live-check`), `RpcError`, `Retry`, `SubId`, `backoff`, `starting_delay`, `encode_params`
- `src/rpc/transport.rs` — `ConnState`, `DropReason`, `LocalEndpoint`, `EngineLocation`, `Transport` trait seam, `LocalTransport` (blocking `tungstenite` over `TcpStream`)
- `src/rpc/discovery.rs` — OpenRPC 1.3.2 capability & document validation, SHA-256 verification, `raw_result`, `supports`, `supports_topic`, `has_field`, `Requirements`
- `src/rpc/discovery_cache.rs` — bounded in-memory LRU cache (`DiscoveryCache`, `discovery_cache_key`, `shared_discovery_cache`)
- `src/rpc/capabilities.rs` — `is_supported`, `is_query_supported`, `supports_method`, `capability_gate` (`CapabilityGate`)
- `src/rpc/topics.rs` — `SUBSCRIPTIONS` metadata table, `TopicEvent`, `read_topic`, `read_legacy`
- `src/rpc/engine_call.rs` — `ENGINE_CALL_*` error codes (`-32050..=-32054`), `is_engine_call_error`, `owns_engine_param`, `named_params`
- `src/rpc/sha256.rs` — self-contained pure-Rust FIPS 180-4 SHA-256 (avoids needing any new crate dependency)
- `src/live_check.rs` — `pub fn run() -> i32` headless `--live-check` runner

## Crate dependencies needed
None beyond `rune-ui/Cargo.toml` (`rune`, `serde`, `serde_json`, `tungstenite = "0.24"`).

## Assumptions about other lanes

### `app` lane (`src/app.rs`, `src/main.rs`)
- `crate::app::State` has `pub conn: crate::rpc::ConnState` and `pub rpc: crate::rpc::Rpc`.
- `crate::app::on_event(s: &mut crate::app::State, ev: &crate::wire::Event, tx: &mut rune::Tx)` exists with that exact signature (per `CONTRACT.md`).
- `Rpc` implements `Default` (unstarted handle, safe for `State::default()` and headless `--scene` snapshots without opening sockets). In `App::on_ready`, `app` should either call `s.rpc.start(handle.clone())` (which drains any calls queued beforehand) or assign `s.rpc = Rpc::connect(handle.clone())`.
- `ConnState::default()` is `ConnState::Connecting` (matching React `store/connection.ts`), while `Rpc`'s own snapshot starts at `ConnState::Closed` until `start`/`connect` runs and transitions `s.conn` through `Connecting -> Open -> Reconnecting -> Closed`.
- `main.rs` calls `crate::live_check::run()` and exits with its `i32` return code when invoked with `--live-check`.
- `rune::AppHandle<State>` and `rune::Tx` are re-exported at the root of `rune` (verified in `/Users/sky/Develop/misc/rune/crates/rune/src/lib.rs` and `crates/rune-host/src/app/handle.rs`).

### `wire` lane (`src/wire/**`)
- `crate::wire::Method` trait has `const NAME: &'static str; type Params: Serialize; type Result: DeserializeOwned;`.
- `crate::wire::Event` implements `serde::Deserialize` for the unwrapped notification payloads of `subscribe_events` (and the unwrapped `event` object inside `subscribe_topics` envelopes).
- `crate::wire::methods` exposes unit structs implementing `Method` with positional tuple `Params` matching `crates/theuth/tests/fixtures/wire/openrpc-v1.json`:
  - `ListSessions`: `Params = ()`, `Result = Vec<SessionSummary>` (only `.len()` is read in `live_check.rs`).
  - `NewSession`: `Params = ()`, `Result = SessionId` (serializes as a JSON string, implements `Clone`).
  - `SetEventFocus`: `Params = (Vec<SessionId>,)`, `Result = ()`.
  - `SubscribeEvents`: `Params = (Option<SessionId>, Option<bool>)` (`BlockingRpc::subscribe` parses the result directly as `SubId`, so `live_check.rs` does not depend on the Rust type of `SubscribeEvents::Result`).
  - `Steer`: `Params = (SessionId, String, Option<InputId>, Vec<String>, Option<Delivery>)`.
  - `LoadSession`: `Params = (SessionId, Option<i64>, Option<u32>, Option<bool>)`, `Result = Loaded` with `pub history: Vec<_>` and `pub model: String`.
- Note on `Params = ()`: `serde_json::to_value(())` produces `Value::Null`; `rpc::encode_params` normalizes `Value::Null` to `Value::Array([])` so jsonrpsee receives `"params":[]`.
- If `SessionId` is generated as distinct newtypes across owners (`method.agent.input.SessionId` vs `method.agent.output.SessionId` vs `method.rpc_2dcompose.input.SessionId`) instead of `pub type SessionId = String`, `live_check.rs` will need `.into()` conversions between `NewSession::Result` and the input params of `SetEventFocus`/`SubscribeEvents`/`Steer`/`LoadSession`. `CONTRACT.md` uses `String` everywhere (`Route::Session(String)`, `focus_session(Option<String>)`), so we assume `SessionId` is `String` (or type alias `pub type SessionId = String`).

### `new-chat` / `pickers` / `composer` / `meta` lanes
- Capability discovery checks are available both via `s.rpc.supports(&Requirements { ... })`, `s.rpc.supports_query(&[...])`, `s.rpc.discovery()`, and standalone functions in `crate::rpc::capabilities` (`is_supported`, `is_query_supported`, `supports_method`, `capability_gate`).

## Open items & deliberate scope cuts
- **Mesh/relay `LinkTransport`**: intentionally skipped per lane brief; `Transport` trait seam is preserved in `src/rpc/transport.rs` so a future `LinkTransport` can plug in without changing `client.rs`.
- **Disk persistence for `DiscoveryCache`**: `discovery-cache.ts` persists verified docs to IndexedDB across Tauri pop-out windows. Rune is single-process with shared in-memory `shared_discovery_cache()`, so reconnects hit memory synchronously without touching `~/.theuth`. Optional disk persistence can be added later if multi-process startup warrants it.
- **`lib/rpc.ts` React Query invalidation (`useInvalidateOn` / `queryKeys`)**: Rune has no React Query layer; event fan-out lives in `crate::app::on_event` per `CONTRACT.md`. Cold-launch deferred queueing (from `lib/rpc.ts` `deferredApi`) is built directly into `Rpc` while initial `Connecting`/`Discovering` is in flight so `App::on_ready` lane `start(s)` calls succeed cleanly.
- **`lib/engine-call.ts` JS `Proxy` (`forEngine`)**: replaced with typed Rust helpers (`ENGINE_CALL_*` constants, `is_engine_call_error`, `owns_engine_param`, `named_params`) since Rust has no runtime `Proxy` over trait methods.
- **`tungstenite` 0.24 compatibility**: `Message::Text(text.to_owned().into())` and `s.to_string()` on `Message::Text(s)` work identically on `tungstenite` 0.24 (`String`) and 0.26+ (`Utf8Bytes`). Handshake uses `TcpStream::connect_timeout` + `tungstenite::client(url, stream)` to avoid `MaybeTlsStream` feature-gate mismatches.
