//! Owner RPCs for terminal history (`TerminalHistoryApi`, design doc 234 §3.4 & contract §7),
//! remote fetch seam (`TerminalRemoteFetcher`), and periodic retention GC task.

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use parking_lot::RwLock;
use rpc_core::{Server, ask, failed};
use runtime::{Runtime, SessionId};
use schemars::JsonSchema;
use search::SearchPage;
use serde::{Deserialize, Serialize};

pub use crate::store::terminals::{
    ReadStream, TerminalCursor, TerminalGcReport, TerminalListFilter, TerminalListPage,
    TerminalReadPage, TerminalReadPageReq, TerminalSearchHit, VisibilityScope,
};
pub use tools::terminal_history::{
    Actor, OscMarkKind, TerminalCommand, TerminalEvent, TerminalFinalize, TerminalHistoryConfig,
    TerminalKind, TerminalRecord, TerminalRecordId, TerminalState, TerminalsConfig,
};
use tools::terminal_history::{plain_txt_path, raw_log_path, raw_zst_path, terminal_dir};

use crate::store::Store;

/// Store abstraction for terminal history queries (backed by [`StoreTerminalBackend`] in
/// production and `test_support::FakeTerminalStore` in unit tests).
#[async_trait]
pub trait TerminalStoreBackend: Send + Sync {
    /// Local mesh engine id (`""` on a lone engine).
    fn engine(&self) -> &str;

    /// Fetch one terminal record respecting `scope`.
    async fn terminal_get(
        &self,
        id: &TerminalRecordId,
        scope: VisibilityScope,
    ) -> anyhow::Result<Option<TerminalRecord>>;

    /// Look up the terminal record id for `(session, job_id)`.
    async fn terminal_id_for_job(
        &self,
        session: SessionId,
        job_id: &str,
    ) -> anyhow::Result<Option<TerminalRecordId>>;

    /// Keyset-paginated listing respecting `scope`.
    async fn terminal_list(
        &self,
        filter: &TerminalListFilter,
        scope: VisibilityScope,
    ) -> anyhow::Result<TerminalListPage>;

    /// Full-text search respecting `scope`.
    async fn terminal_search(
        &self,
        query: &str,
        limit: u32,
        scope: VisibilityScope,
    ) -> anyhow::Result<SearchPage<TerminalSearchHit>>;

    /// Read one scrubbed transcript page respecting `scope`.
    async fn terminal_read_page(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        req: &TerminalReadPageReq,
        scope: VisibilityScope,
    ) -> anyhow::Result<TerminalReadPage>;

    /// Read paged `events.jsonl` entries respecting `scope`.
    async fn terminal_read_events(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        scope: VisibilityScope,
    ) -> anyhow::Result<(Vec<TerminalEvent>, u64, bool)>;

    /// Read segmented OSC 133 commands for `id` respecting `scope`.
    async fn terminal_commands(
        &self,
        id: &TerminalRecordId,
        scope: VisibilityScope,
    ) -> anyhow::Result<Vec<TerminalCommand>>;

    /// Pin or unpin a terminal record.
    async fn terminal_pin(
        &self,
        id: &TerminalRecordId,
        pinned: bool,
    ) -> anyhow::Result<Option<TerminalRecord>>;

    /// Delete a terminal record and its local files.
    async fn terminal_delete(&self, data_dir: &Path, id: &TerminalRecordId)
    -> anyhow::Result<bool>;

    /// Run one retention GC pass under `max_total_bytes`.
    async fn terminal_gc(
        &self,
        data_dir: &Path,
        max_total_bytes: u64,
    ) -> anyhow::Result<TerminalGcReport>;

    /// Transition stale local `running` rows to `lost` on startup.
    async fn terminal_recover_running_on_startup(&self) -> anyhow::Result<Vec<TerminalRecordId>>;

    /// Persist terminal settlement metadata, compression/disk counters, and final FTS5 index.
    async fn terminal_finalize(&self, fin: &TerminalFinalize) -> anyhow::Result<()>;

    /// Optional notification woken whenever a terminal finalizes, allowing the GC loop
    /// to trigger a debounced retention pass (design doc 234 §2.7).
    fn terminal_gc_notify(&self) -> Option<Arc<tokio::sync::Notify>> {
        None
    }
}

/// Adapter backed by `crate::store::Store`.
pub struct StoreTerminalBackend {
    store: Store,
}

impl StoreTerminalBackend {
    /// Wrap the durable store handle.
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[async_trait]
impl TerminalStoreBackend for StoreTerminalBackend {
    fn engine(&self) -> &str {
        self.store.engine()
    }

    async fn terminal_get(
        &self,
        id: &TerminalRecordId,
        scope: VisibilityScope,
    ) -> anyhow::Result<Option<TerminalRecord>> {
        self.store.terminal_get(id, scope).await
    }

    async fn terminal_id_for_job(
        &self,
        session: SessionId,
        job_id: &str,
    ) -> anyhow::Result<Option<TerminalRecordId>> {
        self.store.terminal_id_for_job(session, job_id).await
    }

    async fn terminal_list(
        &self,
        filter: &TerminalListFilter,
        scope: VisibilityScope,
    ) -> anyhow::Result<TerminalListPage> {
        self.store.terminal_list(filter, scope).await
    }

    async fn terminal_search(
        &self,
        query: &str,
        limit: u32,
        scope: VisibilityScope,
    ) -> anyhow::Result<SearchPage<TerminalSearchHit>> {
        self.store.terminal_search(query, limit, scope).await
    }

    async fn terminal_read_page(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        req: &TerminalReadPageReq,
        scope: VisibilityScope,
    ) -> anyhow::Result<TerminalReadPage> {
        self.store
            .terminal_read_page(data_dir, id, req, scope)
            .await
    }

    async fn terminal_read_events(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        scope: VisibilityScope,
    ) -> anyhow::Result<(Vec<TerminalEvent>, u64, bool)> {
        self.store
            .terminal_read_events(data_dir, id, after_index, limit, scope)
            .await
    }

    async fn terminal_commands(
        &self,
        id: &TerminalRecordId,
        scope: VisibilityScope,
    ) -> anyhow::Result<Vec<TerminalCommand>> {
        self.store.terminal_commands(id, scope).await
    }

    async fn terminal_pin(
        &self,
        id: &TerminalRecordId,
        pinned: bool,
    ) -> anyhow::Result<Option<TerminalRecord>> {
        self.store.terminal_pin(id, pinned).await
    }

    async fn terminal_delete(
        &self,
        data_dir: &Path,
        id: &TerminalRecordId,
    ) -> anyhow::Result<bool> {
        self.store.terminal_delete(data_dir, id).await
    }

    async fn terminal_gc(
        &self,
        data_dir: &Path,
        max_total_bytes: u64,
    ) -> anyhow::Result<TerminalGcReport> {
        self.store.terminal_gc(data_dir, max_total_bytes).await
    }

    async fn terminal_recover_running_on_startup(&self) -> anyhow::Result<Vec<TerminalRecordId>> {
        self.store.terminal_recover_running_on_startup().await
    }

    async fn terminal_finalize(&self, fin: &TerminalFinalize) -> anyhow::Result<()> {
        self.store.terminal_finalize(fin).await
    }

    fn terminal_gc_notify(&self) -> Option<Arc<tokio::sync::Notify>> {
        Some(self.store.terminal_gc_notify())
    }
}

// ============================================================================
// Contract §7: Owner RPC wire types, TerminalRemoteFetcher seam, and API trait
// ============================================================================

/// Request payload for `terminal_history_read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalHistoryReadReq {
    /// Target terminal record id.
    pub id: TerminalRecordId,
    /// Stream, byte offset, limit, command_seq, and grep options.
    #[serde(flatten)]
    #[cfg_attr(feature = "ts", ts(flatten))]
    pub page: TerminalReadPageReq,
    /// Internal mesh forwarding flag: when true (forwarded from remote `terminal_read` tool),
    /// owning engine enforces `VisibilityScope::Agent`. Owner clients leave false/omitted.
    #[serde(default)]
    pub agent_scope: bool,
}

/// Reply payload for `terminal_history_events`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalHistoryEventsResp {
    /// Target terminal record id.
    pub id: TerminalRecordId,
    /// Returned events in chronological order.
    pub events: Vec<TerminalEvent>,
    /// Pass as `after_index` to read subsequent events.
    pub next_index: u64,
    /// True once the end of `events.jsonl` was reached.
    pub eof: bool,
    /// True if the owning engine was unreachable so remote events could not be fetched.
    pub partial_remote_offline: bool,
}

/// Typed error returned by [`TerminalRemoteFetcher`].
///
/// Callers MUST only degrade to replicated summary / offline fallback on [`Self::Offline`],
/// and MUST propagate [`Self::Remote`] refusals directly (e.g. `"terminal not found"` when
/// the owning engine denies access under `VisibilityScope::Agent`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteFetchError {
    /// Owning engine is unreachable / offline; caller may degrade to replicated summary.
    Offline(String),
    /// Owning engine was reachable and rejected the request; caller MUST propagate this error.
    Remote(String),
}

impl RemoteFetchError {
    /// Human-readable error message.
    pub fn message(&self) -> &str {
        match self {
            Self::Offline(m) | Self::Remote(m) => m,
        }
    }

    /// Consume and return the inner message.
    pub fn into_message(self) -> String {
        match self {
            Self::Offline(m) | Self::Remote(m) => m,
        }
    }
}

impl std::fmt::Display for RemoteFetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for RemoteFetchError {}

/// Remote fetch seam implemented by L4 (`crates/agent/src/terminal_mesh.rs`) over `ALPN_RPC`.
#[async_trait]
pub trait TerminalRemoteFetcher: Send + Sync {
    /// Fetch a transcript page from `engine`.
    async fn read_remote_page(
        &self,
        engine: &str,
        req: &TerminalHistoryReadReq,
    ) -> Result<TerminalReadPage, RemoteFetchError>;

    /// Fetch paged events from `engine`.
    async fn read_remote_events(
        &self,
        engine: &str,
        id: &TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        agent_scope: bool,
    ) -> Result<TerminalHistoryEventsResp, RemoteFetchError>;

    /// Delete a terminal's on-disk directory on `engine`.
    async fn delete_remote(
        &self,
        engine: &str,
        id: &TerminalRecordId,
    ) -> Result<bool, RemoteFetchError>;
}

/// Default offline fetcher shipped by L3 until Integrator wires L4's `MeshTerminalFetcher`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopRemoteFetcher;

#[async_trait]
impl TerminalRemoteFetcher for NoopRemoteFetcher {
    async fn read_remote_page(
        &self,
        _engine: &str,
        _req: &TerminalHistoryReadReq,
    ) -> Result<TerminalReadPage, RemoteFetchError> {
        Err(RemoteFetchError::Offline(
            "remote engine offline".to_owned(),
        ))
    }

    async fn read_remote_events(
        &self,
        _engine: &str,
        _id: &TerminalRecordId,
        _after_index: Option<u64>,
        _limit: Option<u32>,
        _agent_scope: bool,
    ) -> Result<TerminalHistoryEventsResp, RemoteFetchError> {
        Err(RemoteFetchError::Offline(
            "remote engine offline".to_owned(),
        ))
    }

    async fn delete_remote(
        &self,
        _engine: &str,
        _id: &TerminalRecordId,
    ) -> Result<bool, RemoteFetchError> {
        Err(RemoteFetchError::Offline(
            "remote engine offline".to_owned(),
        ))
    }
}

fn remote_fetcher_slot() -> &'static RwLock<Arc<dyn TerminalRemoteFetcher>> {
    static SLOT: OnceLock<RwLock<Arc<dyn TerminalRemoteFetcher>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(Arc::new(NoopRemoteFetcher)))
}

/// Install the process-wide remote transcript fetcher (wired to L4's `MeshTerminalFetcher` at integration).
pub fn install_remote_fetcher(fetcher: Arc<dyn TerminalRemoteFetcher>) {
    *remote_fetcher_slot().write() = fetcher;
}

/// Return the currently installed remote transcript fetcher (defaults to [`NoopRemoteFetcher`]).
pub fn remote_fetcher() -> Arc<dyn TerminalRemoteFetcher> {
    remote_fetcher_slot().read().clone()
}

/// True when `record_engine` resides on another mesh engine than `local_engine`.
pub(crate) fn is_remote(record_engine: &str, local_engine: &str) -> bool {
    !record_engine.is_empty() && record_engine != local_engine
}

/// Owner-only terminal history RPC methods (design doc 232 §3.4).
#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait TerminalHistoryApi {
    /// Cursor-paginated list of recorded terminals (owner sees all, including private owner PTYs).
    #[method(name = "terminal_history_list", with_extensions)]
    async fn terminal_history_list(
        &self,
        filter: TerminalListFilter,
    ) -> RpcResult<TerminalListPage>;

    /// Full metadata for one recorded terminal by ULID.
    #[method(name = "terminal_history_get", with_extensions)]
    async fn terminal_history_get(&self, id: TerminalRecordId) -> RpcResult<TerminalRecord>;

    /// Paged scrubbed transcript read (`plain` or `raw`); forwards over `ALPN_RPC` when remote
    /// and degrades to replicated `plain_summary` if the owning engine is offline.
    #[method(name = "terminal_history_read", with_extensions)]
    async fn terminal_history_read(
        &self,
        req: TerminalHistoryReadReq,
    ) -> RpcResult<TerminalReadPage>;

    /// Paged actor-attributed `events.jsonl` reader; forwards over `ALPN_RPC` when remote.
    #[method(name = "terminal_history_events", with_extensions)]
    async fn terminal_history_events(
        &self,
        id: TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        agent_scope: Option<bool>,
    ) -> RpcResult<TerminalHistoryEventsResp>;

    /// Segmented OSC 133 commands for a recorded terminal (available offline via replica).
    #[method(name = "terminal_history_commands", with_extensions)]
    async fn terminal_history_commands(
        &self,
        id: TerminalRecordId,
    ) -> RpcResult<Vec<TerminalCommand>>;

    /// Toggle pin exemption from global retention eviction.
    #[method(name = "terminal_history_pin", with_extensions)]
    async fn terminal_history_pin(
        &self,
        id: TerminalRecordId,
        pinned: bool,
    ) -> RpcResult<TerminalRecord>;

    /// Delete a terminal record and its on-disk files (best-effort remote file delete when remote).
    #[method(name = "terminal_history_delete", with_extensions)]
    async fn terminal_history_delete(&self, id: TerminalRecordId) -> RpcResult<bool>;
}

/// Build a backend over `store` (uses the test override when installed under `test-support`).
pub(crate) fn backend_for(store: Store) -> Arc<dyn TerminalStoreBackend> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(overridden) = test_backend_slot().read().clone() {
        return overridden;
    }
    Arc::new(StoreTerminalBackend::new(store))
}

#[cfg(any(test, feature = "test-support"))]
fn test_backend_slot() -> &'static RwLock<Option<Arc<dyn TerminalStoreBackend>>> {
    static SLOT: OnceLock<RwLock<Option<Arc<dyn TerminalStoreBackend>>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Install or clear an in-memory [`TerminalStoreBackend`] override for integration tests.
#[cfg(any(test, feature = "test-support"))]
pub fn set_test_terminal_backend(backend: Option<Arc<dyn TerminalStoreBackend>>) {
    *test_backend_slot().write() = backend;
}

async fn store_backend() -> RpcResult<Arc<dyn TerminalStoreBackend>> {
    let store = ask::<crate::Agents, _>(crate::AGENT_ACTOR, crate::DurableStore).await?;
    Ok(backend_for(store))
}

#[async_trait]
impl TerminalHistoryApiServer for Server {
    async fn terminal_history_list(
        &self,
        ext: &Extensions,
        filter: TerminalListFilter,
    ) -> RpcResult<TerminalListPage> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        handle_list(backend.as_ref(), &filter).await.map_err(failed)
    }

    async fn terminal_history_get(
        &self,
        ext: &Extensions,
        id: TerminalRecordId,
    ) -> RpcResult<TerminalRecord> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        handle_get(backend.as_ref(), &id).await.map_err(failed)
    }

    async fn terminal_history_read(
        &self,
        ext: &Extensions,
        req: TerminalHistoryReadReq,
    ) -> RpcResult<TerminalReadPage> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        let fetcher = remote_fetcher();
        handle_read(backend.as_ref(), fetcher.as_ref(), &self.rt.data_dir, &req)
            .await
            .map_err(failed)
    }

    async fn terminal_history_events(
        &self,
        ext: &Extensions,
        id: TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        agent_scope: Option<bool>,
    ) -> RpcResult<TerminalHistoryEventsResp> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        let fetcher = remote_fetcher();
        handle_events(
            backend.as_ref(),
            fetcher.as_ref(),
            &self.rt.data_dir,
            &id,
            after_index,
            limit,
            agent_scope.unwrap_or(false),
        )
        .await
        .map_err(failed)
    }

    async fn terminal_history_commands(
        &self,
        ext: &Extensions,
        id: TerminalRecordId,
    ) -> RpcResult<Vec<TerminalCommand>> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        handle_commands(backend.as_ref(), &id).await.map_err(failed)
    }

    async fn terminal_history_pin(
        &self,
        ext: &Extensions,
        id: TerminalRecordId,
        pinned: bool,
    ) -> RpcResult<TerminalRecord> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        handle_pin(backend.as_ref(), &id, pinned)
            .await
            .map_err(failed)
    }

    async fn terminal_history_delete(
        &self,
        ext: &Extensions,
        id: TerminalRecordId,
    ) -> RpcResult<bool> {
        rpc_core::owner(ext)?;
        let backend = store_backend().await?;
        let fetcher = remote_fetcher();
        handle_delete(backend.as_ref(), fetcher.as_ref(), &self.rt.data_dir, &id)
            .await
            .map_err(failed)
    }
}

/// Build this domain's RPC module.
pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(
        TerminalHistoryApiServer::into_rpc(server),
        rpc_descriptors(),
    )
    .expect("agent RPC descriptors")
}

// ============================================================================
// Pure handler logic (shared between RPC server, terminal_read, and unit tests)
// ============================================================================

pub(crate) async fn handle_list(
    backend: &dyn TerminalStoreBackend,
    filter: &TerminalListFilter,
) -> Result<TerminalListPage, String> {
    backend
        .terminal_list(filter, VisibilityScope::Owner)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn handle_get(
    backend: &dyn TerminalStoreBackend,
    id: &TerminalRecordId,
) -> Result<TerminalRecord, String> {
    let id = TerminalRecordId::parse(id.as_str())?;
    backend
        .terminal_get(&id, VisibilityScope::Owner)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "terminal not found".to_owned())
}

pub(crate) async fn handle_read(
    backend: &dyn TerminalStoreBackend,
    fetcher: &dyn TerminalRemoteFetcher,
    data_dir: &Path,
    req: &TerminalHistoryReadReq,
) -> Result<TerminalReadPage, String> {
    let id = TerminalRecordId::parse(req.id.as_str())?;
    let scope = if req.agent_scope {
        VisibilityScope::Agent
    } else {
        VisibilityScope::Owner
    };
    let rec = backend
        .terminal_get(&id, scope)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "terminal not found".to_owned())?;

    if is_remote(&rec.engine, backend.engine()) {
        let mut fwd = req.clone();
        fwd.id = id.clone();
        match fetcher.read_remote_page(&rec.engine, &fwd).await {
            Ok(page) => Ok(page),
            Err(RemoteFetchError::Offline(_)) => {
                let commands = backend
                    .terminal_commands(&id, scope)
                    .await
                    .unwrap_or_default();
                Ok(fallback_read_page_from_summary(&rec, &commands, &req.page))
            }
            Err(RemoteFetchError::Remote(msg)) => Err(msg),
        }
    } else {
        backend
            .terminal_read_page(data_dir, &id, &req.page, scope)
            .await
            .map_err(|e| e.to_string())
    }
}

pub(crate) async fn handle_events(
    backend: &dyn TerminalStoreBackend,
    fetcher: &dyn TerminalRemoteFetcher,
    data_dir: &Path,
    id: &TerminalRecordId,
    after_index: Option<u64>,
    limit: Option<u32>,
    agent_scope: bool,
) -> Result<TerminalHistoryEventsResp, String> {
    let id = TerminalRecordId::parse(id.as_str())?;
    let scope = if agent_scope {
        VisibilityScope::Agent
    } else {
        VisibilityScope::Owner
    };
    let rec = backend
        .terminal_get(&id, scope)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "terminal not found".to_owned())?;

    if is_remote(&rec.engine, backend.engine()) {
        match fetcher
            .read_remote_events(&rec.engine, &id, after_index, limit, agent_scope)
            .await
        {
            Ok(resp) => Ok(resp),
            Err(RemoteFetchError::Offline(_)) => Ok(TerminalHistoryEventsResp {
                id,
                events: Vec::new(),
                next_index: after_index.unwrap_or(0),
                eof: true,
                partial_remote_offline: true,
            }),
            Err(RemoteFetchError::Remote(msg)) => Err(msg),
        }
    } else {
        let (events, next_index, eof) = backend
            .terminal_read_events(data_dir, &id, after_index, limit, scope)
            .await
            .map_err(|e| e.to_string())?;
        Ok(TerminalHistoryEventsResp {
            id,
            events,
            next_index,
            eof,
            partial_remote_offline: false,
        })
    }
}

pub(crate) async fn handle_commands(
    backend: &dyn TerminalStoreBackend,
    id: &TerminalRecordId,
) -> Result<Vec<TerminalCommand>, String> {
    let id = TerminalRecordId::parse(id.as_str())?;
    let _ = backend
        .terminal_get(&id, VisibilityScope::Owner)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "terminal not found".to_owned())?;
    backend
        .terminal_commands(&id, VisibilityScope::Owner)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) async fn handle_pin(
    backend: &dyn TerminalStoreBackend,
    id: &TerminalRecordId,
    pinned: bool,
) -> Result<TerminalRecord, String> {
    let id = TerminalRecordId::parse(id.as_str())?;
    backend
        .terminal_pin(&id, pinned)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "terminal not found".to_owned())
}

pub(crate) async fn handle_delete(
    backend: &dyn TerminalStoreBackend,
    fetcher: &dyn TerminalRemoteFetcher,
    data_dir: &Path,
    id: &TerminalRecordId,
) -> Result<bool, String> {
    let id = TerminalRecordId::parse(id.as_str())?;
    if let Some(rec) = backend
        .terminal_get(&id, VisibilityScope::Owner)
        .await
        .map_err(|e| e.to_string())?
        && is_remote(&rec.engine, backend.engine())
        && let Err(err) = fetcher.delete_remote(&rec.engine, &id).await
    {
        tracing::warn!(
            terminal_id = %id,
            engine = %rec.engine,
            error = %err,
            "remote terminal file delete failed; deleting replicated metadata locally"
        );
    }
    backend
        .terminal_delete(data_dir, &id)
        .await
        .map_err(|e| e.to_string())
}

/// Degrade gracefully to replicated `plain_summary` (or replicated `TerminalCommand.output_preview`
/// when `command_seq` is requested) if the owning engine is unreachable.
pub(crate) fn fallback_read_page_from_summary(
    rec: &TerminalRecord,
    commands: &[TerminalCommand],
    req: &TerminalReadPageReq,
) -> TerminalReadPage {
    let source_text: &str = match req.command_seq {
        Some(seq) => commands
            .iter()
            .find(|c| c.seq == seq)
            .map(|c| c.output_preview.as_str())
            .unwrap_or(""),
        None => rec.plain_summary.as_str(),
    };
    let mut page = slice_text_page(
        source_text,
        req.offset,
        req.limit,
        req.grep.as_deref(),
        rec.raw_truncated_bytes,
    );
    page.partial_remote_offline = true;
    page.notice = Some(format!(
        "owning engine {} is offline; showing replicated summary",
        rec.engine
    ));
    page
}

/// Slice UTF-8 text into a scrubbed [`TerminalReadPage`] (tail when `offset` is `None`,
/// optional case-insensitive substring or `/regex/` line filter).
pub(crate) fn slice_text_page(
    source: &str,
    offset: Option<u64>,
    limit: Option<u32>,
    grep: Option<&str>,
    truncated_middle_bytes: u64,
) -> TerminalReadPage {
    slice_text_page_with(source, offset, limit, grep, truncated_middle_bytes, &|s| {
        tools::secrets::redact(s).into_owned()
    })
}

fn slice_text_page_with(
    source: &str,
    offset: Option<u64>,
    limit: Option<u32>,
    grep: Option<&str>,
    truncated_middle_bytes: u64,
    redact: &impl Fn(&str) -> String,
) -> TerminalReadPage {
    let limit = u64::from(limit.unwrap_or(16 * 1024).clamp(1, 64 * 1024));
    // Redact the full in-memory source BEFORE grep filtering or page slicing so
    // `grep` can never act as a secret-membership oracle and secrets straddling
    // page boundaries (`lo`/`hi`) cannot leak unredacted halves.
    let scrubbed = redact(source);
    let filtered = match grep.filter(|g| !g.is_empty()) {
        Some(pattern) => filter_lines(&scrubbed, pattern),
        None => scrubbed,
    };
    let bytes = filtered.as_bytes();
    let total = bytes.len() as u64;
    let start = offset
        .unwrap_or_else(|| total.saturating_sub(limit))
        .min(total);
    let end = start.saturating_add(limit).min(total);
    let mut lo = start as usize;
    let mut hi = (end as usize).min(bytes.len());
    while lo < bytes.len() && !filtered.is_char_boundary(lo) {
        lo += 1;
    }
    hi = hi.max(lo);
    while hi > lo && !filtered.is_char_boundary(hi) {
        hi -= 1;
    }
    TerminalReadPage {
        text: filtered[lo..hi].to_owned(),
        start: lo as u64,
        end: hi as u64,
        total_bytes: total,
        eof: hi as u64 >= total,
        truncated_middle_bytes,
        partial_remote_offline: false,
        notice: None,
    }
}

/// Filter lines by case-insensitive substring or `/regex/` (with 1-based line numbers).
pub(crate) fn filter_lines(text: &str, pattern: &str) -> String {
    let regex = pattern
        .strip_prefix('/')
        .and_then(|s| s.strip_suffix('/'))
        .filter(|inner| !inner.is_empty())
        .and_then(|inner| regex::Regex::new(inner).ok());
    let needle_lower = pattern.to_lowercase();
    let mut out = String::new();
    for (idx, line) in text.lines().enumerate() {
        let matched = match &regex {
            Some(re) => re.is_match(line),
            None => line.to_lowercase().contains(&needle_lower),
        };
        if matched {
            use std::fmt::Write as _;
            let _ = writeln!(out, "{}: {line}", idx + 1);
        }
    }
    out
}

// ============================================================================
// Background retention GC & startup recovery task (design doc 232 §2.1 & §2.7)
// ============================================================================

/// Startup delay before the first global retention GC pass (30 s per design §2.7).
const GC_STARTUP_DELAY: Duration = Duration::from_secs(30);
/// Periodic interval between global retention GC passes (5 min per design §2.7).
const GC_INTERVAL: Duration = Duration::from_secs(300);
/// Debounce window after a `terminal_finalize` wake before running GC (design §2.7).
const GC_FINALIZE_DEBOUNCE: Duration = Duration::from_secs(5);

/// Concurrency cap for background startup-recovery `vt100` renders (design §2.5).
static RECOVERY_RENDER_SEMAPHORE: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));

/// Run one retention GC pass and return its report.
pub async fn run_gc_once(
    backend: &dyn TerminalStoreBackend,
    data_dir: &Path,
    max_total_bytes: u64,
) -> anyhow::Result<TerminalGcReport> {
    if max_total_bytes == 0 {
        return Ok(TerminalGcReport::default());
    }
    backend.terminal_gc(data_dir, max_total_bytes).await
}

/// Low-priority startup recovery pass for crashed local terminals that still have an
/// uncompressed `raw.log` without `raw.log.zst`: runs final middle truncation, renders +
/// scrubs `plain.txt`, compresses `raw.log` → `raw.log.zst`, computes `disk_bytes`, and
/// finalizes the DB row + FTS5 index (design doc 234 §2.1 & §2.7).
pub async fn recover_crashed_terminals(
    backend: &dyn TerminalStoreBackend,
    data_dir: &Path,
    cfg: &TerminalHistoryConfig,
    ids: &[TerminalRecordId],
    shutdown: &tokio_util::sync::CancellationToken,
) {
    for id in ids {
        if shutdown.is_cancelled() {
            break;
        }
        let rec = match backend.terminal_get(id, VisibilityScope::Owner).await {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(err) => {
                tracing::warn!(
                    terminal_id = %id,
                    error = %err,
                    "startup recovery: failed to fetch recovered terminal record"
                );
                continue;
            }
        };

        let raw_path = raw_log_path(data_dir, id);
        let zst_path = raw_zst_path(data_dir, id);
        if !raw_path.exists() || zst_path.exists() {
            continue;
        }

        let Ok(permit) = Arc::clone(&RECOVERY_RENDER_SEMAPHORE).acquire_owned().await else {
            break;
        };

        let plain_path = plain_txt_path(data_dir, id);
        let dir = terminal_dir(data_dir, id);
        let cap = cfg.max_bytes_per_terminal;
        let max_plain = cfg.max_plain_bytes_per_terminal;
        let summary_bytes = cfg.summary_bytes;
        let zstd_level = cfg.zstd_level.clamp(1, 19);
        let rec_for_work = rec.clone();
        let id_for_work = id.clone();

        let fin_res = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let raw_len_before = std::fs::metadata(&raw_path).map(|m| m.len()).unwrap_or(0);
            let total_raw_bytes = rec_for_work.total_raw_bytes.max(raw_len_before);
            let mut raw_head_bytes = rec_for_work.raw_head_bytes;
            let mut raw_truncated_bytes = rec_for_work.raw_truncated_bytes;

            if cap > 0
                && raw_len_before > cap
                && let Ok((_new_len, head_bytes, dropped)) =
                    compact_raw_log_for_recovery(&raw_path, cap, total_raw_bytes, raw_head_bytes)
            {
                raw_head_bytes = head_bytes;
                raw_truncated_bytes = dropped;
            }

            let plain_raw = render_raw_for_recovery(
                &raw_path,
                rec_for_work.kind,
                rec_for_work.rows.unwrap_or(40),
                rec_for_work.cols.unwrap_or(120),
                max_plain,
            );
            let scrubbed_plain = tools::secrets::redact(&plain_raw);
            let total_plain_bytes = scrubbed_plain.len() as u64;
            let capped_plain =
                tools::terminal_log::truncate_middle_plain(&scrubbed_plain, max_plain);
            if let Err(err) = write_atomic_private(&plain_path, capped_plain.as_bytes()) {
                tracing::warn!(
                    terminal_id = %id_for_work,
                    error = %err,
                    "startup recovery: plain.txt write failed"
                );
            }
            let plain_summary =
                tools::terminal_log::truncate_middle_plain(&capped_plain, summary_bytes);

            let raw_compressed =
                match tools::terminal_log::compress_raw_to_zst(&raw_path, &zst_path, zstd_level) {
                    Ok(()) => true,
                    Err(err) => {
                        tracing::warn!(
                            terminal_id = %id_for_work,
                            error = %err,
                            "startup recovery: raw.log zstd compression failed"
                        );
                        false
                    }
                };
            let disk_bytes = tools::terminal_log::dir_disk_bytes(&dir);

            TerminalFinalize {
                id: id_for_work,
                state: TerminalState::Lost,
                exit: rec_for_work.exit.or_else(|| Some("lost".to_owned())),
                exit_code: rec_for_work.exit_code,
                ended_ms: rec_for_work
                    .ended_ms
                    .unwrap_or_else(platform::time::now_ms_i64),
                last_cwd: rec_for_work.last_cwd,
                has_shell_integration: rec_for_work.has_shell_integration,
                total_raw_bytes,
                total_plain_bytes,
                raw_truncated_bytes,
                raw_head_bytes,
                raw_compressed,
                disk_bytes,
                plain_summary,
                plain_path,
            }
        })
        .await;

        match fin_res {
            Ok(fin) => {
                if let Err(err) = backend.terminal_finalize(&fin).await {
                    tracing::warn!(
                        terminal_id = %id,
                        error = %err,
                        "startup recovery: terminal_finalize failed"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(
                    terminal_id = %id,
                    error = %err,
                    "startup recovery: blocking task failed"
                );
            }
        }
    }
}

fn open_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn write_atomic_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("txt.tmp");
    let mut f = open_private_file(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

fn trim_utf8_tail(buf: &[u8]) -> usize {
    let mut len = buf.len();
    for back in 0..4.min(buf.len()) {
        let candidate = buf.len() - back;
        if std::str::from_utf8(&buf[candidate.saturating_sub(4)..candidate]).is_ok() {
            len = candidate;
            break;
        }
    }
    len
}

fn skip_utf8_lead(buf: &[u8]) -> usize {
    let mut skip = 0;
    while skip < buf.len().min(3) && (buf[skip] & 0b1100_0000) == 0b1000_0000 {
        skip += 1;
    }
    skip
}

fn compact_raw_log_for_recovery(
    path: &Path,
    cap: u64,
    total_raw_bytes: u64,
    existing_head_bytes: u64,
) -> std::io::Result<(u64, u64, u64)> {
    let meta_len = std::fs::metadata(path)?.len();
    if cap == 0 || meta_len <= cap {
        return Ok((
            meta_len,
            existing_head_bytes,
            total_raw_bytes.saturating_sub(meta_len),
        ));
    }

    let head_target = if existing_head_bytes > 0 {
        existing_head_bytes.min(cap / 5).min(meta_len)
    } else {
        (cap / 5).min(meta_len)
    };
    let est_dropped = total_raw_bytes.saturating_sub(cap).max(meta_len - cap);
    let probe_sentinel = tools::terminal_log::raw_truncation_sentinel(est_dropped);
    let tail_target = cap
        .saturating_sub(head_target)
        .saturating_sub(probe_sentinel.len() as u64);

    let mut src = std::fs::File::open(path)?;
    let mut head_buf = vec![0u8; head_target as usize];
    src.read_exact(&mut head_buf)?;
    let head_len = trim_utf8_tail(&head_buf);
    head_buf.truncate(head_len);

    let tail_seek = meta_len.saturating_sub(tail_target).max(head_len as u64);
    src.seek(SeekFrom::Start(tail_seek))?;
    let mut tail_buf = Vec::with_capacity((meta_len - tail_seek) as usize);
    src.read_to_end(&mut tail_buf)?;
    let tail_skip = skip_utf8_lead(&tail_buf);
    let tail_slice = &tail_buf[tail_skip..];

    let kept_logical = head_buf.len() as u64 + tail_slice.len() as u64;
    let dropped = total_raw_bytes.saturating_sub(kept_logical);
    let sentinel = tools::terminal_log::raw_truncation_sentinel(dropped);

    let tmp_path = path.with_extension("log.tmp");
    let mut tmp = open_private_file(&tmp_path)?;
    tmp.write_all(&head_buf)?;
    tmp.write_all(sentinel.as_bytes())?;
    tmp.write_all(tail_slice)?;
    tmp.sync_all()?;
    drop(tmp);
    drop(src);
    std::fs::rename(&tmp_path, path)?;

    let new_len = head_buf.len() as u64 + sentinel.len() as u64 + tail_slice.len() as u64;
    Ok((new_len, head_buf.len() as u64, dropped))
}

fn render_raw_for_recovery(
    raw_path: &Path,
    kind: TerminalKind,
    rows: u16,
    cols: u16,
    max_plain: u64,
) -> String {
    let Ok(bytes) = std::fs::read(raw_path) else {
        return String::new();
    };
    if kind == TerminalKind::ShellJob {
        if !bytes.contains(&0x1b) && !bytes.contains(&b'\r') {
            return String::from_utf8_lossy(&bytes).into_owned();
        }
        let mut normalized = Vec::with_capacity(bytes.len() + 64);
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' && (i == 0 || bytes[i - 1] != b'\r') {
                normalized.push(b'\r');
            }
            normalized.push(b);
        }
        let opts = tools::render::RenderOptions {
            cols: cols.max(1),
            rows: rows.max(1),
            scrollback: 10_000,
            head_cap: max_plain as usize,
            drop_alt_screen: true,
        };
        let mut text = tools::render::render(&normalized, &opts).text;
        if bytes.ends_with(b"\n") && !text.ends_with('\n') {
            text.push('\n');
        }
        return text;
    }

    let opts = tools::render::RenderOptions {
        cols: cols.max(1),
        rows: rows.max(1),
        scrollback: 10_000,
        head_cap: max_plain as usize,
        drop_alt_screen: true,
    };
    tools::render::render(&bytes, &opts).text
}

/// Spawn startup `Running -> Lost` recovery and periodic global retention GC (30 s after startup,
/// then every 5 minutes) until `rt.shutdown` cancels.
pub fn start_gc_task(rt: Runtime, backend: Arc<dyn TerminalStoreBackend>) {
    let cfg = rt
        .section::<TerminalsConfig>("terminals")
        .unwrap_or_default();
    let data_dir: PathBuf = rt.data_dir.clone();
    tokio::spawn(async move {
        // Recover any local `running` rows left behind by a prior crash, then render,
        // compress, index, and account `disk_bytes` for leftover `raw.log` files.
        match backend.terminal_recover_running_on_startup().await {
            Ok(ids) if !ids.is_empty() => {
                tracing::info!(
                    count = ids.len(),
                    "recovered stale running terminal records as lost"
                );
                recover_crashed_terminals(
                    backend.as_ref(),
                    &data_dir,
                    &cfg.history,
                    &ids,
                    &rt.shutdown,
                )
                .await;
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(error = %err, "terminal history startup recovery failed");
            }
        }

        if !cfg.history.enabled || cfg.history.max_total_bytes == 0 {
            return;
        }
        run_gc_loop(
            backend,
            data_dir,
            cfg.history.max_total_bytes,
            GC_STARTUP_DELAY,
            GC_INTERVAL,
            GC_FINALIZE_DEBOUNCE,
            rt.shutdown.clone(),
        )
        .await;
    });
}

/// Periodic + finalize-debounced global retention GC loop (design doc 234 §2.7).
async fn run_gc_loop(
    backend: Arc<dyn TerminalStoreBackend>,
    data_dir: PathBuf,
    max_total_bytes: u64,
    startup_delay: Duration,
    interval: Duration,
    finalize_debounce: Duration,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let gc_notify = backend.terminal_gc_notify();

    tokio::select! {
        _ = shutdown.cancelled() => return,
        _ = tokio::time::sleep(startup_delay) => {}
    }

    let mut warned_over_cap = false;
    loop {
        // Consume any pre-existing finalize wake before inspecting the DB so
        // wakes that arrived prior to this pass are covered by this sweep,
        // while any finalize that commits *during* `run_gc_once` arms a fresh wake.
        if let Some(notify) = &gc_notify {
            tokio::select! {
                biased;
                _ = notify.notified() => {}
                _ = std::future::ready(()) => {}
            }
        }

        match run_gc_once(backend.as_ref(), &data_dir, max_total_bytes).await {
            Ok(report) => {
                if report.evicted_count > 0 {
                    tracing::info!(
                        evicted = report.evicted_count,
                        freed_bytes = report.freed_bytes,
                        remaining_bytes = report.remaining_bytes,
                        "terminal history retention GC reclaimed disk space"
                    );
                }
                if report.over_cap_pinned_or_running && !warned_over_cap {
                    tracing::warn!(
                        remaining_bytes = report.remaining_bytes,
                        cap_bytes = max_total_bytes,
                        "terminal history pinned/running records exceed max_total_bytes; refusing to evict them"
                    );
                    warned_over_cap = true;
                } else if !report.over_cap_pinned_or_running {
                    warned_over_cap = false;
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "terminal history retention GC failed");
            }
        }

        let woke_by_finalize = match &gc_notify {
            Some(notify) => {
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = tokio::time::sleep(interval) => false,
                    _ = notify.notified() => true,
                }
            }
            None => {
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = tokio::time::sleep(interval) => false,
                }
            }
        };

        if woke_by_finalize {
            // Debounce rapid bursts of terminal finalizations into a single GC pass.
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(finalize_debounce) => {}
            }
        }
    }
}

// ============================================================================
// In-memory fake backend for unit and search integration tests
// ============================================================================

/// In-memory fake terminal store and fixtures for unit/integration tests.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use parking_lot::Mutex;
    use search::{MatchRange, SearchPage};
    use std::collections::HashMap;

    #[derive(Default)]
    struct Inner {
        records: HashMap<TerminalRecordId, TerminalRecord>,
        plain: HashMap<TerminalRecordId, String>,
        raw: HashMap<TerminalRecordId, String>,
        commands: HashMap<TerminalRecordId, Vec<TerminalCommand>>,
        events: HashMap<TerminalRecordId, Vec<TerminalEvent>>,
    }

    /// In-memory fake store backend used by unit tests and `rpc-compose` search tests.
    pub struct FakeTerminalStore {
        engine: String,
        inner: Mutex<Inner>,
    }

    impl FakeTerminalStore {
        /// Create an empty fake store belonging to `engine`.
        pub fn new(engine: impl Into<String>) -> Self {
            Self {
                engine: engine.into(),
                inner: Mutex::new(Inner::default()),
            }
        }

        /// Insert a recorded terminal with its plain/raw transcripts, commands, and events.
        pub fn insert(
            &self,
            rec: TerminalRecord,
            plain: impl Into<String>,
            raw: impl Into<String>,
            commands: Vec<TerminalCommand>,
            events: Vec<TerminalEvent>,
        ) {
            let mut g = self.inner.lock();
            let id = rec.id.clone();
            g.records.insert(id.clone(), rec);
            g.plain.insert(id.clone(), plain.into());
            g.raw.insert(id.clone(), raw.into());
            g.commands.insert(id.clone(), commands);
            g.events.insert(id, events);
        }

        /// Inspect a stored record directly (bypasses scope checks).
        pub fn record(&self, id: &TerminalRecordId) -> Option<TerminalRecord> {
            self.inner.lock().records.get(id).cloned()
        }
    }

    fn visible(rec: &TerminalRecord, scope: VisibilityScope) -> bool {
        match scope {
            VisibilityScope::Owner => true,
            VisibilityScope::Agent => rec.agent_visible,
        }
    }

    #[async_trait]
    impl TerminalStoreBackend for FakeTerminalStore {
        fn engine(&self) -> &str {
            &self.engine
        }

        async fn terminal_get(
            &self,
            id: &TerminalRecordId,
            scope: VisibilityScope,
        ) -> anyhow::Result<Option<TerminalRecord>> {
            let g = self.inner.lock();
            Ok(g.records.get(id).filter(|r| visible(r, scope)).cloned())
        }

        async fn terminal_id_for_job(
            &self,
            session: SessionId,
            job_id: &str,
        ) -> anyhow::Result<Option<TerminalRecordId>> {
            let g = self.inner.lock();
            let mut matches: Vec<&TerminalRecord> = g
                .records
                .values()
                .filter(|r| r.session_id == Some(session) && r.job_id.as_deref() == Some(job_id))
                .collect();
            matches.sort_by(|a, b| {
                b.started_ms
                    .cmp(&a.started_ms)
                    .then_with(|| b.id.cmp(&a.id))
            });
            Ok(matches.first().map(|r| r.id.clone()))
        }

        async fn terminal_list(
            &self,
            filter: &TerminalListFilter,
            scope: VisibilityScope,
        ) -> anyhow::Result<TerminalListPage> {
            let g = self.inner.lock();
            let mut rows: Vec<TerminalRecord> = g
                .records
                .values()
                .filter(|r| visible(r, scope))
                .filter(|r| filter.kind.is_none_or(|k| r.kind == k))
                .filter(|r| filter.engine.as_deref().is_none_or(|e| r.engine == e))
                .filter(|r| filter.session_id.is_none_or(|s| r.session_id == Some(s)))
                .filter(|r| filter.state.is_none_or(|st| r.state == st))
                .filter(|r| !filter.pinned_only || r.pinned)
                .filter(|r| !filter.agent_visible_only || r.agent_visible)
                .filter(|r| {
                    filter.query.as_deref().is_none_or(|q| {
                        let ql = q.to_lowercase();
                        r.command.to_lowercase().contains(&ql)
                            || r.plain_summary.to_lowercase().contains(&ql)
                            || r.name
                                .as_deref()
                                .is_some_and(|n| n.to_lowercase().contains(&ql))
                    })
                })
                .filter(|r| {
                    filter.before.as_ref().is_none_or(|cur| {
                        (r.started_ms, r.id.as_str()) < (cur.started_ms, cur.id.as_str())
                    })
                })
                .cloned()
                .collect();
            rows.sort_by(|a, b| {
                b.started_ms
                    .cmp(&a.started_ms)
                    .then_with(|| b.id.cmp(&a.id))
            });
            let lim = filter.limit.unwrap_or(50).clamp(1, 200) as usize;
            let has_more = rows.len() > lim;
            rows.truncate(lim);
            let next_cursor = has_more.then(|| {
                let last = rows.last().expect("has_more implies non-empty");
                TerminalCursor {
                    started_ms: last.started_ms,
                    id: last.id.clone(),
                }
            });
            Ok(TerminalListPage {
                records: rows,
                next_cursor,
                has_more,
            })
        }

        async fn terminal_search(
            &self,
            query: &str,
            limit: u32,
            scope: VisibilityScope,
        ) -> anyhow::Result<SearchPage<TerminalSearchHit>> {
            let g = self.inner.lock();
            let ql = query.trim().to_lowercase();
            let mut hits = Vec::new();
            for rec in g.records.values().filter(|r| visible(r, scope)) {
                let plain = g
                    .plain
                    .get(&rec.id)
                    .map(String::as_str)
                    .unwrap_or(rec.plain_summary.as_str());
                let cmds = g.commands.get(&rec.id).map(Vec::as_slice).unwrap_or(&[]);
                let matched_cmd = cmds.iter().find(|c| {
                    c.command_text
                        .as_deref()
                        .is_some_and(|t| t.to_lowercase().contains(&ql))
                        || c.output_preview.to_lowercase().contains(&ql)
                });
                let haystack = if let Some(cmd) = matched_cmd {
                    if cmd.output_preview.to_lowercase().contains(&ql) {
                        cmd.output_preview.as_str()
                    } else {
                        cmd.command_text.as_deref().unwrap_or("")
                    }
                } else if plain.to_lowercase().contains(&ql) {
                    plain
                } else if rec.command.to_lowercase().contains(&ql) {
                    rec.command.as_str()
                } else {
                    continue;
                };
                let start_byte = haystack.to_lowercase().find(&ql).unwrap_or(0);
                let start_char = haystack[..start_byte].chars().count() as u32;
                let end_char = start_char + query.trim().chars().count() as u32;
                let command_seq = matched_cmd.map(|c| c.seq);
                let href = match command_seq {
                    Some(seq) => format!("{}#cmd-{seq}", rec.id.href()),
                    None => rec.id.href(),
                };
                hits.push(TerminalSearchHit {
                    id: rec.id.clone(),
                    href,
                    kind: rec.kind,
                    engine: rec.engine.clone(),
                    session_id: rec.session_id,
                    name: rec.name.clone(),
                    command: rec.command.clone(),
                    cwd: rec.cwd.clone(),
                    state: rec.state,
                    exit: rec.exit.clone(),
                    started_ms: rec.started_ms,
                    ended_ms: rec.ended_ms,
                    pinned: rec.pinned,
                    agent_visible: rec.agent_visible,
                    command_seq,
                    is_local_transcript: !is_remote(&rec.engine, &self.engine),
                    snippet: haystack.to_owned(),
                    ranges: vec![MatchRange {
                        start: start_char,
                        end: end_char,
                    }],
                });
            }
            hits.sort_by(|a, b| {
                b.started_ms
                    .cmp(&a.started_ms)
                    .then_with(|| b.id.cmp(&a.id))
            });
            Ok(SearchPage::ready(hits, limit))
        }

        async fn terminal_read_page(
            &self,
            _data_dir: &Path,
            id: &TerminalRecordId,
            req: &TerminalReadPageReq,
            scope: VisibilityScope,
        ) -> anyhow::Result<TerminalReadPage> {
            let g = self.inner.lock();
            let rec = g
                .records
                .get(id)
                .filter(|r| visible(r, scope))
                .ok_or_else(|| anyhow::anyhow!("terminal not found"))?;
            let full = match req.stream {
                ReadStream::Plain => g
                    .plain
                    .get(id)
                    .map(String::as_str)
                    .unwrap_or(rec.plain_summary.as_str()),
                ReadStream::Raw => g.raw.get(id).map(String::as_str).unwrap_or(""),
            };
            let slice = if let Some(seq) = req.command_seq {
                let cmd = g
                    .commands
                    .get(id)
                    .and_then(|cs| cs.iter().find(|c| c.seq == seq))
                    .ok_or_else(|| anyhow::anyhow!("command #{seq} not found"))?;
                let (s, e) = match req.stream {
                    ReadStream::Plain => (
                        cmd.plain_start as usize,
                        cmd.plain_end.unwrap_or(full.len() as u64) as usize,
                    ),
                    ReadStream::Raw => (
                        cmd.raw_start as usize,
                        cmd.raw_end.unwrap_or(full.len() as u64) as usize,
                    ),
                };
                let s = s.min(full.len());
                let e = e.min(full.len()).max(s);
                &full[s..e]
            } else {
                full
            };
            Ok(slice_text_page(
                slice,
                req.offset,
                req.limit,
                req.grep.as_deref(),
                rec.raw_truncated_bytes,
            ))
        }

        async fn terminal_read_events(
            &self,
            _data_dir: &Path,
            id: &TerminalRecordId,
            after_index: Option<u64>,
            limit: Option<u32>,
            scope: VisibilityScope,
        ) -> anyhow::Result<(Vec<TerminalEvent>, u64, bool)> {
            let g = self.inner.lock();
            if !g.records.get(id).is_some_and(|r| visible(r, scope)) {
                anyhow::bail!("terminal not found");
            }
            let all = g.events.get(id).map(Vec::as_slice).unwrap_or(&[]);
            let start = after_index.unwrap_or(0) as usize;
            let lim = limit.unwrap_or(100).clamp(1, 500) as usize;
            if start >= all.len() {
                return Ok((Vec::new(), all.len() as u64, true));
            }
            let end = (start + lim).min(all.len());
            Ok((all[start..end].to_vec(), end as u64, end >= all.len()))
        }

        async fn terminal_commands(
            &self,
            id: &TerminalRecordId,
            scope: VisibilityScope,
        ) -> anyhow::Result<Vec<TerminalCommand>> {
            let g = self.inner.lock();
            if !g.records.get(id).is_some_and(|r| visible(r, scope)) {
                return Ok(Vec::new());
            }
            Ok(g.commands.get(id).cloned().unwrap_or_default())
        }

        async fn terminal_pin(
            &self,
            id: &TerminalRecordId,
            pinned: bool,
        ) -> anyhow::Result<Option<TerminalRecord>> {
            let mut g = self.inner.lock();
            let Some(rec) = g.records.get_mut(id) else {
                return Ok(None);
            };
            rec.pinned = pinned;
            Ok(Some(rec.clone()))
        }

        async fn terminal_delete(
            &self,
            _data_dir: &Path,
            id: &TerminalRecordId,
        ) -> anyhow::Result<bool> {
            let mut g = self.inner.lock();
            g.plain.remove(id);
            g.raw.remove(id);
            g.commands.remove(id);
            g.events.remove(id);
            Ok(g.records.remove(id).is_some())
        }

        async fn terminal_gc(
            &self,
            _data_dir: &Path,
            max_total_bytes: u64,
        ) -> anyhow::Result<TerminalGcReport> {
            let mut g = self.inner.lock();
            let mut total: u64 = g
                .records
                .values()
                .filter(|r| r.engine == self.engine)
                .map(|r| r.disk_bytes)
                .sum();
            let mut candidates: Vec<(i64, TerminalRecordId, u64)> = g
                .records
                .values()
                .filter(|r| {
                    r.engine == self.engine && !r.pinned && r.state != TerminalState::Running
                })
                .map(|r| {
                    (
                        r.ended_ms.unwrap_or(r.started_ms),
                        r.id.clone(),
                        r.disk_bytes,
                    )
                })
                .collect();
            candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            let mut evicted_count = 0;
            let mut freed_bytes = 0;
            for (_, id, bytes) in candidates {
                if total <= max_total_bytes {
                    break;
                }
                g.records.remove(&id);
                g.plain.remove(&id);
                g.raw.remove(&id);
                g.commands.remove(&id);
                g.events.remove(&id);
                total = total.saturating_sub(bytes);
                evicted_count += 1;
                freed_bytes += bytes;
            }
            Ok(TerminalGcReport {
                evicted_count,
                freed_bytes,
                remaining_bytes: total,
                over_cap_pinned_or_running: total > max_total_bytes,
            })
        }

        async fn terminal_recover_running_on_startup(
            &self,
        ) -> anyhow::Result<Vec<TerminalRecordId>> {
            let mut g = self.inner.lock();
            let mut recovered = Vec::new();
            for rec in g.records.values_mut() {
                if rec.engine == self.engine && rec.state == TerminalState::Running {
                    rec.state = TerminalState::Lost;
                    rec.exit = Some("lost".to_owned());
                    rec.ended_ms = Some(chrono::Utc::now().timestamp_millis());
                    recovered.push(rec.id.clone());
                }
            }
            Ok(recovered)
        }

        async fn terminal_finalize(&self, fin: &TerminalFinalize) -> anyhow::Result<()> {
            let mut g = self.inner.lock();
            if let Some(rec) = g.records.get_mut(&fin.id) {
                rec.state = fin.state;
                rec.exit = fin.exit.clone();
                rec.exit_code = fin.exit_code;
                rec.ended_ms = Some(fin.ended_ms);
                if fin.last_cwd.is_some() {
                    rec.last_cwd = fin.last_cwd.clone();
                }
                rec.has_shell_integration |= fin.has_shell_integration;
                rec.total_raw_bytes = fin.total_raw_bytes;
                rec.total_plain_bytes = fin.total_plain_bytes;
                rec.raw_truncated_bytes = fin.raw_truncated_bytes;
                rec.raw_head_bytes = fin.raw_head_bytes;
                rec.raw_compressed = fin.raw_compressed;
                rec.disk_bytes = fin.disk_bytes;
                rec.plain_summary = fin.plain_summary.clone();
            }
            if let Ok(plain) = std::fs::read_to_string(&fin.plain_path) {
                g.plain.insert(fin.id.clone(), plain);
            }
            Ok(())
        }
    }

    /// Build a fixture [`TerminalRecord`] for tests.
    pub fn sample_record(
        id: &str,
        kind: TerminalKind,
        engine: &str,
        session_id: Option<SessionId>,
        job_id: Option<&str>,
        agent_visible: bool,
        started_ms: i64,
    ) -> TerminalRecord {
        TerminalRecord {
            id: TerminalRecordId::parse(id).unwrap(),
            kind,
            engine: engine.to_owned(),
            opener: TerminalRecord::derive_opener(kind, session_id, engine),
            session_id,
            job_id: job_id.map(str::to_owned),
            call_id: None,
            name: None,
            command: "zsh".to_owned(),
            cwd: "/tmp".to_owned(),
            last_cwd: Some("/tmp".to_owned()),
            state: TerminalState::Settled,
            exit: Some("exited 0".to_owned()),
            exit_code: Some(0),
            started_ms,
            ended_ms: Some(started_ms + 5000),
            rows: Some(24),
            cols: Some(80),
            agent_visible,
            visible_sessions: session_id.into_iter().collect(),
            pinned: false,
            has_shell_integration: false,
            total_raw_bytes: 128,
            total_plain_bytes: 64,
            raw_truncated_bytes: 0,
            raw_head_bytes: 0,
            raw_compressed: true,
            disk_bytes: 1024,
            plain_summary: String::new(),
            updated_ms: started_ms + 5000,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    const ID_OWNER: &str = "01JXYZ00000000000000000001";
    const ID_AGENT: &str = "01JXYZ00000000000000000002";
    const ID_REMOTE: &str = "01JXYZ00000000000000000003";

    #[test]
    fn ulid_generate_is_monotonic_and_parse_validates() {
        let a = TerminalRecordId::generate();
        let b = TerminalRecordId::generate();
        assert!(b > a, "{a} should precede {b}");
        assert_eq!(TerminalRecordId::parse(a.as_str()).unwrap(), a);
        assert!(a.href().starts_with("theuth://terminals/"));
        assert!(TerminalRecordId::parse("short").is_err());
        // Lowercase and forbidden Crockford letters I/L/O/U must be rejected.
        assert!(TerminalRecordId::parse("01jxyz00000000000000000001").is_err());
        assert!(TerminalRecordId::parse("01JXYZ0000000000000000000I").is_err());
        assert!(TerminalRecordId::parse("01JXYZ0000000000000000000L").is_err());
        assert!(TerminalRecordId::parse("01JXYZ0000000000000000000O").is_err());
        assert!(TerminalRecordId::parse("01JXYZ0000000000000000000U").is_err());
        assert!(TerminalRecordId::parse("../etc/passwd0000000000000").is_err());
    }

    #[tokio::test]
    async fn owner_rpcs_reject_guest_peers() {
        let dir = crate::test_dir("rpc-terminals-guest");
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let server = Server::new(rt);
        let (guest_peer, _guard) = rpc_core::RpcPeer::open_guest([1u8; 32], [2u8; 32]);
        let mut guest_ext = Extensions::new();
        guest_ext.insert(guest_peer);
        let id = TerminalRecordId::parse(ID_OWNER).unwrap();

        assert!(
            TerminalHistoryApiServer::terminal_history_list(
                &server,
                &guest_ext,
                TerminalListFilter::default()
            )
            .await
            .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_get(&server, &guest_ext, id.clone())
                .await
                .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_read(
                &server,
                &guest_ext,
                TerminalHistoryReadReq {
                    id: id.clone(),
                    page: TerminalReadPageReq::default(),
                    agent_scope: false,
                }
            )
            .await
            .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_events(
                &server,
                &guest_ext,
                id.clone(),
                None,
                None,
                None
            )
            .await
            .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_commands(&server, &guest_ext, id.clone())
                .await
                .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_pin(&server, &guest_ext, id.clone(), true)
                .await
                .is_err()
        );
        assert!(
            TerminalHistoryApiServer::terminal_history_delete(&server, &guest_ext, id)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn owner_handlers_list_paginate_read_pin_delete_and_degrade_offline() {
        let dir = crate::test_dir("rpc-terminals-handlers");
        let store = FakeTerminalStore::new("local-eng");
        let s1 = SessionId::new();

        let owner_rec = sample_record(
            ID_OWNER,
            TerminalKind::OwnerPty,
            "local-eng",
            None,
            Some("main"),
            false,
            1000,
        );
        let agent_rec = sample_record(
            ID_AGENT,
            TerminalKind::AgentPty,
            "local-eng",
            Some(s1),
            Some("j1"),
            true,
            2000,
        );
        let mut remote_rec = sample_record(
            ID_REMOTE,
            TerminalKind::AgentPty,
            "peer-eng",
            Some(s1),
            Some("j2"),
            true,
            3000,
        );
        remote_rec.plain_summary = "replicated summary line\nsecond line".to_owned();

        store.insert(
            owner_rec,
            "owner private output",
            "\x1b[31mowner\x1b[0m",
            vec![],
            vec![],
        );
        store.insert(
            agent_rec,
            "agent output\nerror: boom",
            "raw agent",
            vec![],
            vec![TerminalEvent::Input {
                at_ms: 2100,
                actor: Actor::Session {
                    id: s1,
                    engine: "local-eng".into(),
                },
                text: Some("cargo test\n".into()),
                keys: vec![],
                suppressed_echo_off: false,
                raw_offset: 0,
            }],
        );
        store.insert(remote_rec, "", "", vec![], vec![]);

        // Pagination: limit 2 returns newest 2 (`ID_REMOTE`, `ID_AGENT`), then cursor fetches `ID_OWNER`.
        let p1 = handle_list(
            &store,
            &TerminalListFilter {
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(p1.records.len(), 2);
        assert!(p1.has_more);
        assert_eq!(p1.records[0].id.as_str(), ID_REMOTE);
        assert_eq!(p1.records[1].id.as_str(), ID_AGENT);

        let p2 = handle_list(
            &store,
            &TerminalListFilter {
                before: p1.next_cursor,
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(p2.records.len(), 1);
        assert!(!p2.has_more);
        assert_eq!(p2.records[0].id.as_str(), ID_OWNER);

        // Owner reads private OwnerPty, while forwarded agent_scope=true hides it.
        let owner_page = handle_read(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            &TerminalHistoryReadReq {
                id: TerminalRecordId::parse(ID_OWNER).unwrap(),
                page: TerminalReadPageReq::default(),
                agent_scope: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(owner_page.text, "owner private output");

        let err = handle_read(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            &TerminalHistoryReadReq {
                id: TerminalRecordId::parse(ID_OWNER).unwrap(),
                page: TerminalReadPageReq::default(),
                agent_scope: true,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, "terminal not found");

        // Remote read with offline peer degrades to replicated plain_summary.
        let offline = handle_read(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            &TerminalHistoryReadReq {
                id: TerminalRecordId::parse(ID_REMOTE).unwrap(),
                page: TerminalReadPageReq::default(),
                agent_scope: false,
            },
        )
        .await
        .unwrap();
        assert!(offline.partial_remote_offline);
        assert_eq!(offline.text, "replicated summary line\nsecond line");
        assert!(offline.notice.unwrap().contains("peer-eng is offline"));

        // Remote events degrade cleanly when peer is offline.
        let evs = handle_events(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            &TerminalRecordId::parse(ID_REMOTE).unwrap(),
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert!(evs.partial_remote_offline);
        assert!(evs.events.is_empty());
        assert!(evs.eof);

        // Pin & unpin.
        let pinned = handle_pin(&store, &TerminalRecordId::parse(ID_OWNER).unwrap(), true)
            .await
            .unwrap();
        assert!(pinned.pinned);

        // Delete remote triggers remote delete attempt + local deletion.
        struct SpyFetcher(AtomicBool);
        #[async_trait]
        impl TerminalRemoteFetcher for SpyFetcher {
            async fn read_remote_page(
                &self,
                _: &str,
                _: &TerminalHistoryReadReq,
            ) -> Result<TerminalReadPage, RemoteFetchError> {
                Err(RemoteFetchError::Remote("terminal not found".into()))
            }
            async fn read_remote_events(
                &self,
                _: &str,
                _: &TerminalRecordId,
                _: Option<u64>,
                _: Option<u32>,
                _: bool,
            ) -> Result<TerminalHistoryEventsResp, RemoteFetchError> {
                Err(RemoteFetchError::Remote("terminal not found".into()))
            }
            async fn delete_remote(
                &self,
                _: &str,
                _: &TerminalRecordId,
            ) -> Result<bool, RemoteFetchError> {
                self.0.store(true, Ordering::SeqCst);
                Ok(true)
            }
        }
        let spy = SpyFetcher(AtomicBool::new(false));
        // Remote refusal (`RemoteFetchError::Remote`) MUST propagate and NEVER degrade to summary.
        let refused_read = handle_read(
            &store,
            &spy,
            dir.path(),
            &TerminalHistoryReadReq {
                id: TerminalRecordId::parse(ID_REMOTE).unwrap(),
                page: TerminalReadPageReq::default(),
                agent_scope: true,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(refused_read, "terminal not found");
        let refused_evs = handle_events(
            &store,
            &spy,
            dir.path(),
            &TerminalRecordId::parse(ID_REMOTE).unwrap(),
            None,
            None,
            true,
        )
        .await
        .unwrap_err();
        assert_eq!(refused_evs, "terminal not found");

        assert!(
            handle_delete(
                &store,
                &spy,
                dir.path(),
                &TerminalRecordId::parse(ID_REMOTE).unwrap()
            )
            .await
            .unwrap()
        );
        assert!(spy.0.load(Ordering::SeqCst));
        assert!(
            store
                .record(&TerminalRecordId::parse(ID_REMOTE).unwrap())
                .is_none()
        );
    }

    #[tokio::test]
    async fn gc_evicts_oldest_unpinned_and_preserves_pinned_and_running() {
        let dir = crate::test_dir("rpc-terminals-gc");
        let store = FakeTerminalStore::new("local-eng");

        let mut old_unpinned = sample_record(
            ID_OWNER,
            TerminalKind::OwnerPty,
            "local-eng",
            None,
            None,
            false,
            1000,
        );
        old_unpinned.disk_bytes = 600;
        let mut pinned = sample_record(
            ID_AGENT,
            TerminalKind::AgentPty,
            "local-eng",
            None,
            None,
            true,
            500,
        );
        pinned.pinned = true;
        pinned.disk_bytes = 600;
        let mut running = sample_record(
            ID_REMOTE,
            TerminalKind::AgentPty,
            "local-eng",
            None,
            None,
            true,
            400,
        );
        running.state = TerminalState::Running;
        running.ended_ms = None;
        running.disk_bytes = 600;

        store.insert(old_unpinned, "", "", vec![], vec![]);
        store.insert(pinned, "", "", vec![], vec![]);
        store.insert(running, "", "", vec![], vec![]);

        let report = run_gc_once(&store, dir.path(), 1000).await.unwrap();
        assert_eq!(report.evicted_count, 1);
        assert_eq!(report.freed_bytes, 600);
        assert_eq!(report.remaining_bytes, 1200);
        assert!(report.over_cap_pinned_or_running);
        assert!(
            store
                .record(&TerminalRecordId::parse(ID_OWNER).unwrap())
                .is_none()
        );
        assert!(
            store
                .record(&TerminalRecordId::parse(ID_AGENT).unwrap())
                .is_some()
        );
        assert!(
            store
                .record(&TerminalRecordId::parse(ID_REMOTE).unwrap())
                .is_some()
        );
    }

    #[test]
    fn slice_text_page_redacts_before_grep_and_across_slice_boundaries() {
        let secret = "sk-live-secret-12345678";
        let source = format!("prefix {secret} suffix\nnormal line\n");
        let redact = |s: &str| s.replace(secret, "[REDACTED]");

        // 1. Grep must NOT match the raw secret (redaction runs BEFORE grep).
        let grep_page = slice_text_page_with(
            &source,
            Some(0),
            Some(1024),
            Some("sk-live-secret"),
            0,
            &redact,
        );
        assert!(
            grep_page.text.is_empty(),
            "grep matched raw secret before redaction: {:?}",
            grep_page.text
        );

        // Grep for visible context returns the already-redacted line.
        let ctx_page =
            slice_text_page_with(&source, Some(0), Some(1024), Some("prefix"), 0, &redact);
        assert!(ctx_page.text.contains("[REDACTED]"));
        assert!(!ctx_page.text.contains(secret));

        // 2. Slicing right across the middle of where the secret sits cannot leak either half.
        let half1 = slice_text_page_with(&source, Some(0), Some(12), None, 0, &redact);
        let half2 = slice_text_page_with(&source, Some(12), Some(20), None, 0, &redact);
        let joined = format!("{}{}", half1.text, half2.text);
        assert!(!joined.contains("sk-live"));
        assert!(!joined.contains("12345678"));
        assert!(joined.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn startup_recovery_renders_compresses_indexes_and_accounts_disk_bytes() {
        let dir = crate::test_dir("rpc-terminals-startup-recovery");
        let data_dir = dir.path();
        let store = Store::open(
            &data_dir.join("sessions.sqlite"),
            Some(mesh::EngineId("eng-recover".into())),
        )
        .await
        .unwrap();

        let id = TerminalRecordId::generate();
        let mut rec = sample_record(
            id.as_str(),
            TerminalKind::AgentPty,
            "eng-recover",
            Some(SessionId::new()),
            Some("j1"),
            true,
            1_000,
        );
        rec.state = TerminalState::Running;
        rec.exit = None;
        rec.ended_ms = None;
        rec.disk_bytes = 0;
        rec.raw_compressed = false;
        rec.plain_summary.clear();
        store.terminal_insert(&rec).await.unwrap();

        // Simulate a crash: raw.log exists with ANSI output, no raw.log.zst and no plain.txt.
        let tdir = terminal_dir(data_dir, &id);
        std::fs::create_dir_all(&tdir).unwrap();
        let raw_path = raw_log_path(data_dir, &id);
        let raw_payload = b"\x1b[32mcrashed_recovery_unique_needle\x1b[0m\r\nline two\r\n";
        std::fs::write(&raw_path, raw_payload).unwrap();

        let backend = StoreTerminalBackend::new(store.clone());
        let recovered = backend.terminal_recover_running_on_startup().await.unwrap();
        assert_eq!(recovered, vec![id.clone()]);

        let cfg = TerminalHistoryConfig::default();
        let cancel = tokio_util::sync::CancellationToken::new();
        recover_crashed_terminals(&backend, data_dir, &cfg, &recovered, &cancel).await;

        // raw.log compressed atomically into raw.log.zst; plain.txt rendered and scrubbed.
        assert!(
            !raw_path.exists(),
            "raw.log should be unlinked after zst compression"
        );
        let zst_path = raw_zst_path(data_dir, &id);
        assert!(zst_path.exists(), "raw.log.zst should exist");
        let decompressed = tools::terminal_log::decompress_zst(&zst_path).unwrap();
        assert_eq!(decompressed, raw_payload);

        let plain_path = plain_txt_path(data_dir, &id);
        assert!(plain_path.exists(), "plain.txt should exist");
        let plain_text = std::fs::read_to_string(&plain_path).unwrap();
        assert!(plain_text.contains("crashed_recovery_unique_needle"));
        assert!(!plain_text.contains("\x1b[32m"));

        // DB row finalized with raw_compressed = true, disk_bytes > 0, and FTS5 indexed.
        let updated = store
            .terminal_get(&id, VisibilityScope::Owner)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.state, TerminalState::Lost);
        assert!(updated.raw_compressed);
        assert!(updated.disk_bytes > 0);
        assert!(
            updated
                .plain_summary
                .contains("crashed_recovery_unique_needle")
        );

        let hits = store
            .terminal_search("crashed_recovery_unique_needle", 10, VisibilityScope::Agent)
            .await
            .unwrap();
        assert_eq!(hits.hits.len(), 1);
        assert_eq!(hits.hits[0].id, id);

        store.close().await;
    }

    #[tokio::test]
    async fn debounced_gc_loop_wakes_after_terminal_finalize_and_coalesces_bursts() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_path_buf();
        let store = Store::open(
            &data_dir.join("sessions.sqlite"),
            Some(mesh::EngineId("eng-gc-debounce".into())),
        )
        .await
        .unwrap();

        // Seed one settled terminal under the 1_000-byte cap (600 bytes).
        let id1 = TerminalRecordId::generate();
        let mut rec1 = sample_record(
            id1.as_str(),
            TerminalKind::AgentPty,
            "eng-gc-debounce",
            Some(SessionId::new()),
            Some("j1"),
            true,
            1_000,
        );
        rec1.state = TerminalState::Settled;
        rec1.ended_ms = Some(1_100);
        rec1.disk_bytes = 600;
        store.terminal_insert(&rec1).await.unwrap();
        let dir1 = terminal_dir(&data_dir, &id1);
        std::fs::create_dir_all(&dir1).unwrap();
        std::fs::write(plain_txt_path(&data_dir, &id1), "old terminal\n").unwrap();

        let backend: Arc<dyn TerminalStoreBackend> =
            Arc::new(StoreTerminalBackend::new(store.clone()));
        let shutdown = tokio_util::sync::CancellationToken::new();
        let loop_handle = tokio::spawn(run_gc_loop(
            Arc::clone(&backend),
            data_dir.clone(),
            1_000,
            Duration::from_millis(20),
            Duration::from_secs(60), // far longer than test timeout
            Duration::from_millis(60),
            shutdown.clone(),
        ));

        // Let the initial startup sweep run; rec1 (600 <= 1_000) must survive.
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            store
                .terminal_get(&id1, VisibilityScope::Owner)
                .await
                .unwrap()
                .is_some()
        );

        // Finalize two more terminals back-to-back (total 1_800 > 1_000) to trigger
        // debounced GC well before the 60s periodic interval.
        let mut ids = Vec::new();
        for (i, started) in [(2u64, 2_000i64), (3u64, 3_000i64)] {
            let id = TerminalRecordId::generate();
            let mut rec = sample_record(
                id.as_str(),
                TerminalKind::AgentPty,
                "eng-gc-debounce",
                Some(SessionId::new()),
                Some(&format!("j{i}")),
                true,
                started,
            );
            rec.state = TerminalState::Running;
            rec.ended_ms = None;
            rec.disk_bytes = 0;
            store.terminal_insert(&rec).await.unwrap();
            let tdir = terminal_dir(&data_dir, &id);
            std::fs::create_dir_all(&tdir).unwrap();
            let plain_path = plain_txt_path(&data_dir, &id);
            std::fs::write(&plain_path, format!("terminal {i}\n")).unwrap();
            store
                .terminal_finalize(&TerminalFinalize {
                    id: id.clone(),
                    state: TerminalState::Settled,
                    exit: Some("exited 0".to_owned()),
                    exit_code: Some(0),
                    ended_ms: started + 100,
                    last_cwd: None,
                    has_shell_integration: false,
                    total_raw_bytes: 600,
                    total_plain_bytes: 16,
                    raw_truncated_bytes: 0,
                    raw_head_bytes: 0,
                    raw_compressed: true,
                    disk_bytes: 600,
                    plain_summary: format!("terminal {i}"),
                    plain_path,
                })
                .await
                .unwrap();
            ids.push(id);
        }

        // Wait up to 2s for the debounced GC pass to evict the two oldest records (id1, id2)
        // so remaining disk_bytes (600 for id3) <= 1_000.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let r1 = store
                .terminal_get(&id1, VisibilityScope::Owner)
                .await
                .unwrap();
            let r2 = store
                .terminal_get(&ids[0], VisibilityScope::Owner)
                .await
                .unwrap();
            if r1.is_none() && r2.is_none() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "debounced GC did not evict oldest records after terminal_finalize"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        assert!(
            !dir1.exists(),
            "evicted oldest terminal dir must be removed"
        );
        assert!(
            store
                .terminal_get(&ids[1], VisibilityScope::Owner)
                .await
                .unwrap()
                .is_some(),
            "newest terminal (600 <= 1_000) must survive"
        );

        shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), loop_handle).await;
        store.close().await;
    }
}
