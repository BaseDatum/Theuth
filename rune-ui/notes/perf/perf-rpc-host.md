# Lane Notes: `perf-rpc-host`

## Owned Files Modified
- `rune-ui/src/app.rs`
- `rune-ui/src/rpc/client.rs`
- `rune-ui/src/rpc/transport.rs`

## Summary of Changes
1. **`src/app.rs` (`State::default`, `setup`, `poll`, `build_app`)**
   - Removed synchronous `crate::sidebar::prefs::hydrate_state(&mut state)` from `State::default()`; kept `crate::sidebar::sync_header_flags(&mut state)`.
   - Wired `crate::bg::set_waker(waker)` in `setup()`, plus `crate::rpc::transport::register_ui_thread()` when `!rune::is_headless()`.
   - Updated `poll()` call to `crate::composer_meta::poll(s, crate::composer_meta::money::now_ms(), tx)` matching the frozen `perf-ui-composer` signature.
   - Added `env_duration_ms()` in `build_app()` wiring optional `RUNE_PERF_WATCHDOG_MS` (`App::stall_watchdog`) and `RUNE_COMMIT_BUDGET_MS` (`App::commit_budget`) when set to a `u64 > 0`.
   - Called `crate::bg::set_handle(handle.clone())` before registering `on_ready`.
   - Inside `on_ready`'s `handle.update(...)`, kept `tx.instant()` and added `crate::bg::warm_local_tz()` and `crate::sidebar::prefs::hydrate_async()` alongside `s.rpc.start(rpc_handle)` and `start_lanes(s)`.

2. **`src/rpc/client.rs` (off-thread decode, `call_map`, coalesced `MainFeed` batching)**
   - Replaced `RawDoneCb` on `Cmd::Call`, `PendingKind::User`, `QueuedCall`, and `StartingRetry` with `WorkerFinishCb = Box<dyn FnOnce(Result<Value, RpcError>) -> UiApplyCb + Send + 'static>` (works seamlessly in `pre_start_queue` before `Rpc::start`).
   - Implemented frozen `Rpc::call_map<M, R>(params, map, done)` (`CONTRACT.md § P.3.2`) running `serde_json::from_value::<M::Result>(val)` and `map(typed)` on the `theuth-rpc` worker thread before delivering `Result<R, RpcError>` via `handle.update`.
   - Refactored `Rpc::call<M>` to delegate to `Rpc::call_map::<M, M::Result>(params, std::convert::identity, done)` so every existing typed RPC call automatically decodes off-thread.
   - Kept `Rpc::fire<M>`, `Rpc::call_raw`, `Rpc::fire_raw`, and `BlockingRpc` unchanged in external behavior and framing.
   - Added `event_batch: Vec<crate::wire::Event>` and `event_batch_since: Option<Instant>` to `Worker<T>`, coalescing `SubOwner::MainFeed` notifications into a single `self.handle.update(move |s, tx| { for ev in batch { crate::app::on_event(s, &ev, tx); } })` flush when:
     - `event_batch.len() >= 64` (`EVENT_BATCH_MAX`),
     - the 8 ms coalescing window (`EVENT_BATCH_WINDOW`) elapses (checked in `receive_frame` and `tick_timers`, with `next_io_slice` capped at constant `8 ms` while non-empty to avoid `setsockopt` churn),
     - `transport.recv` returns `RecvOutcome::Timeout` or `RecvOutcome::Closed`,
     - or right before delivering any RPC response (`deliver_done`), `Cmd::DeliverLocal`, `SubOwner::Custom` stream item, `ConnState` transition (`set_conn_state`), `Discovery` phase wake (`set_discovery`), `on_transport_lost`, or `shutdown` (strict FIFO ordering preserved).
   - Bonus zero-clone improvement in `Worker::receive_frame`: changed `frame.as_object()` to `frame.as_object_mut()` and `obj.remove("result")` instead of `obj.get("result").cloned()`, eliminating a redundant multi-MB `serde_json::Value` deep clone on large responses like `ListSessions`.

3. **`src/rpc/transport.rs` (zero-I/O `LocalTransport::from_env` & off-thread `discover` guard)**
   - Replaced the boxed closure in `LocalTransport::from_env` / `from_data_dir` with a lightweight `enum Resolver { Env, DataDir(PathBuf), Custom(EndpointResolver) }` so `LocalTransport::from_env` performs zero filesystem I/O, zero env reads, and zero closure allocation on the UI thread; `EngineLocation::discover` executes lazily inside `LocalTransport::connect` (`Worker::dial` on `theuth-rpc`, or `BlockingRpc::connect_local` for `--live-check`).
   - Added `pub(crate) fn register_ui_thread()` (called once in `app::setup` when `!rune::is_headless()`) and `debug_assert!(!is_ui_thread(), ...)` in `EngineLocation::discover` so debug builds guarantee discovery I/O never runs on the live Rune UI thread while remaining safe for `--live-check` and headless tests.

## Deviations & Integrator Notes
- **`where M::Result: Send + 'static` bound on `Rpc::call<M>`**:
  - `crate::wire::Method` in `src/wire/mod.rs` (generated, not owned by this lane) declares `type Result: DeserializeOwned;` without `+ Send + 'static`.
  - Moving `serde_json::from_value::<M::Result>(val)` onto the `theuth-rpc` worker thread requires sending `Result<M::Result, RpcError>` across threads into `UiApplyCb` (`Box<dyn FnOnce(&mut State, &mut Tx) + Send + 'static>`), so `Rpc::call<M>` now carries `where M::Result: Send + 'static`.
  - All generated wire types in `src/wire/types/` are plain `Send + 'static` serde types, and there are zero generic `Method` wrappers in the codebase, so every existing call site compiles unchanged.
  - `Rpc::call_map<M, R>` matches `CONTRACT.md § P.3.2` verbatim with no extra bound on `M::Result` (only `R: Send + 'static`), because `M::Result` is decoded and consumed locally on `theuth-rpc`.
  - **No mandatory integrator edits outside owned files.** (Optional future cleanup: add `+ Send + 'static` to `Method::Result` in `tools/gen_wire.py` / `src/wire/mod.rs` if generic `Method` wrappers are ever introduced.)
