# Lane `doc-sync` — Integrator Notes

## 1. Frozen Skeleton vs `CONTRACT.md § L.6.1` Naming Reconciliation

The skeleton files in `rune-ui/src/doc_sync/` (and peer callers already in tree: `viewers/editor/blocks.rs`, `viewers/editor/find_plugin.rs`, `viewers/notebooks/store.rs`, `whiteboard/pencil_gestures.rs`) use different names/arities from the earlier summary in `CONTRACT.md § L.6.1` and the lane brief. Per the hard rule ("The FROZEN signatures in the skeleton and CONTRACT.md win over any name in your lane brief: keep them verbatim; do not add parallel duplicates of seam types"), **all skeleton types, fields, enum variants, and function signatures were kept verbatim**:

| `CONTRACT.md § L.6.1` / Brief | Actual Frozen Skeleton (Kept Verbatim) | Notes |
|---|---|---|
| `DocSession` | `DocChannel` (`provider.rs`) | Re-exported from `doc_sync`. Stored in `DocSyncState.channels`. |
| `ConnectionStatus` (`Idle, Connecting, Synced, Reconnecting, Offline`) | `DocConnectionState` (`Idle, Opening, Synced, Reconnecting, Error(String)`) + `SaveStatusKind` (`Idle, Saving, Saved, Offline(usize), Error(String)`) + `DocStatus` (`Connecting, Live, Readonly, Offline, Closed`) | Exhaustive matches on `DocConnectionState` / `SaveStatusKind` stay untouched; full React `DocStatus` parity is available via `doc_sync::doc_status(s, doc_id)`. |
| `ensure_open(s, doc_id, kind, tx)` | `ensure_open(s: &mut State, doc_id: &str, tx: &mut Tx)` | Already called with 3 args by `viewers/notebooks/store.rs`. Also added `ensure_open_with_guest(s, doc_id, Option<GuestUser>, tx)`. |
| `release(s, doc_id, tx)` | `release(s: &mut State, doc_id: &str)` | Wake keys left idle by `release` are canceled on the next `poll` tick. |
| `apply_local_update` | `transact_local(s, doc_id, origin, f, tx) -> bool` + added `apply_local_update(s, doc_id, Vec<u8>, tx) -> bool` | Both exist cleanly without conflicting. |
| `send_awareness` | `awareness::broadcast_awareness(s, doc_id, Value)` + added `doc_sync::send_awareness(s, doc_id, Value)` | Both delegate to `provider::send_awareness`. |
| `DocClose` RPC | `doc_unsubscribe` via `s.rpc.unsubscribe_stream(handle)` | No `DocClose` method exists in `rune-ui/src/wire/methods.rs` or `crates/document/src/rpc_documents.rs`. Closing a document unsubscribes its `doc_subscribe` stream (matching `provider.ts` `destroy()`). |

**Integrator action (only if another lane coded against `CONTRACT.md § L.6.1` names instead of the skeleton):**
- If a consumer references `doc_sync::DocSession` or `doc_sync::ConnectionStatus`, update that consumer to use `doc_sync::DocChannel` / `doc_sync::DocConnectionState` (or `doc_sync::DocStatus`), or add type aliases if appropriate after inspecting all callers.

## 2. React Sources Ported vs Brief Filenames

The brief listed `docSync.ts`, `yjsProvider.ts`, `docAwareness.ts`; those filenames do not exist in `crates/desktop/ui/src/`. The actual React files ported are:
- `crates/desktop/ui/src/lib/doc/provider.ts` (full `EngineProvider` state machine, `PinnedUserAwareness`, `AgentPresence`, `GuestUser`, `Authored`, `acquire`/`release`, 48 KiB batching, 1 MiB unconfirmed cap, state-vector resend + catch-all push, `UpdateTooLarge`/`DocTooLarge` refusal, `NotHub`/`slow`/`hub_moved`/`server_moved` resync, exponential backoff).
- `crates/desktop/ui/src/lib/doc/queue.ts` (in-memory FIFO update queue, `PendingUpdate`, merge/batching helpers; note on IndexedDB below).
- `crates/desktop/ui/src/components/share/ParticipantStrip.tsx` (`Participant` extraction, agent exclusion, local-first + client-id sorting).
- `crates/desktop/ui/src/components/editor/Editor.tsx` (`AgentPresence` extraction semantics).

## 3. Design Decisions & Parity Notes

1. **Binary `y-protocols` awareness framing**: `doc_awareness` sends and receives standard base64 of `yrs::sync::AwarenessUpdate::encode_v1()` (verified against `crates/document/src/actor.rs:944-946` and `provider.ts:408,424,476`), NOT raw JSON. Local callers pass ergonomic `serde_json::Value` patches to `broadcast_awareness` / `send_awareness`, which merge into `yrs::sync::Awareness` (enforcing `PinnedUserAwareness` for share-link guests) and encode the `y-protocols` binary frame.
2. **Private `ChannelRuntime` side-table on `DocSyncState`**: To preserve the exact frozen struct layout of `DocChannel` (so struct literals in tests/scenes never break), internal per-channel state (`yrs::sync::Awareness`, `server_sv`, `unconfirmed`, `flush_due_ms`, `retries`, `agent_presence`, `participants`, `authored_log`, `wire_meta`, `server`/`dual`, `terminally_closed`) lives in `DocSyncState.runtime: BTreeMap<String, ChannelRuntime>`, created lazily if a `DocChannel` was inserted directly into `channels`.
3. **Time units**: Rune's `poll(s, now, tx)` passes `now` in monotonic seconds, while frozen `DocChannel`/`PendingUpdate`/`PeerPresence` timestamps are Unix epoch milliseconds (`queued_at_ms`, `last_saved_ms`, `retry_at_ms`, `last_seen_ms`). All `doc_sync` timestamps consistently use `SystemTime::now()` epoch milliseconds, and wake keys pass `Duration::from_millis(...)`.
4. **IndexedDB `DocStore` (`queue.ts`)**: In the React app (`provider.ts:183`), `DocStore` is only instantiated for non-local remote link engines (`engine === LOCAL ? null : new DocStore(engine, id)`), and browser IndexedDB does not exist in native Rust/Rune. The local desktop engine (`rune-ui`) runs with in-memory queue + 1 MiB unconfirmed tracking + state-vector catch-all repair, matching React's `LOCAL` path identically. If cross-restart offline persistence for remote link engines is added later, hook disk snapshot/queue restore into `provider::ensure_open_with_guest` and `enqueue_local_update`.
5. **No unconditional polling**: `sync_wakes` arms `WakeKey::DOC_SYNC_FLUSH` strictly when a synced channel has `flush_due_ms` and non-empty `pending`, and `WakeKey::DOC_SYNC_RETRY` strictly when a `Reconnecting` channel has `retry_at_ms`, canceling each wake key as soon as no channel requires it.

## 4. External File Edits Needed by Integrator

None required for `doc_sync` itself:
- `Cargo.toml` already has `yrs = { version = "=0.28.2", features = ["sync"] }` and `base64 = "0.23"`.
- `src/app.rs` already calls `doc_sync::start`, `doc_sync::on_event`, and `doc_sync::poll`.
- `src/bg.rs` already defines `wake_keys::DOC_SYNC_RETRY` and `wake_keys::DOC_SYNC_FLUSH`.
- `src/main.rs` already declares `mod doc_sync;`.
