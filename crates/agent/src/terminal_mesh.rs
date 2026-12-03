//! Cross-engine terminal history fetcher over `ALPN_RPC` (`theuth/rpc/1`) with
//! a bounded read-through disk cache and offline replicated-summary degradation
//! (design doc 232 §4.2).
//!
//! Full transcripts (`raw.log(.zst)`, `plain.txt`, `events.jsonl`) stay on the
//! owning engine; `terminal_records` (with bounded `plain_summary`) and
//! `terminal_commands` (with bounded `output_preview`) replicate across the mesh
//! via `Store::replicate_records`.
//!
//! [`MeshTerminalFetcher`] implements [`TerminalRemoteFetcher`]:
//! - Forwards `terminal_history_read`, `terminal_history_events`, and
//!   `terminal_history_delete` over `ALPN_RPC` using the exact transport path of
//!   [`crate::shells::AgentTerminalMesh`].
//! - Caches completed (`state != Running`) remote pages/events under
//!   `<data_dir>/terminals/.remote-cache/<ulid>/` with an independent LRU budget
//!   (default 128 MiB), strictly segregating owner-scoped and agent-scoped
//!   entries so private owner terminals can never leak via cache.
//! - Degrades gracefully when the owning engine is offline by serving cached
//!   pages if present or slicing the replicated `plain_summary` / command
//!   `output_preview` with `partial_remote_offline = true`, while preserving
//!   `VisibilityScope::Agent` privacy (`"terminal not found"` for unshared
//!   owner terminals).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use replica::{PeerId, Transport};
use sha2::{Digest as _, Sha256};

use crate::rpc_forward as forward;
use crate::shells::{PeerRpcError, call_peer_rpc, resolve_target};

/// 232-MIRROR(L4): local mirror of §1/§4/§7 types and `TerminalRemoteFetcher`
/// trait until L1 + L3 merge. At integration, delete `mod mirror`, import the
/// canonical types from `tools::terminal_history`, `crate::store::terminals`,
/// and `crate::rpc_terminals`, and wire `Arc<crate::store::Store>` as the
/// `TerminalRemoteLookup` backend.
#[allow(missing_docs)]
pub mod mirror {
    use runtime::SessionId;
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use tools::Key;

    pub use tools::shell_registry::osc_segment::{OscMarkKind, TerminalRecordId};

    /// Who produced an input event in `events.jsonl` (contract §1).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum Actor {
        Owner,
        Session { id: SessionId, engine: String },
    }

    /// One append-only event line in `events.jsonl` (contract §1).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum TerminalEvent {
        Input {
            at_ms: i64,
            actor: Actor,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            text: Option<String>,
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            keys: Vec<Key>,
            #[serde(default)]
            suppressed_echo_off: bool,
            raw_offset: u64,
        },
        Resize {
            at_ms: i64,
            rows: u16,
            cols: u16,
            raw_offset: u64,
        },
        Cwd {
            at_ms: i64,
            cwd: String,
            raw_offset: u64,
        },
        Mark {
            at_ms: i64,
            kind: OscMarkKind,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            exit_code: Option<i32>,
            raw_offset: u64,
        },
        Exit {
            at_ms: i64,
            exit: String,
            raw_offset: u64,
        },
    }

    /// Output stream selector (contract §4).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    #[serde(rename_all = "snake_case")]
    pub enum ReadStream {
        #[default]
        Plain,
        Raw,
    }

    /// Paged read request (contract §4).
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    pub struct TerminalReadPageReq {
        #[serde(default)]
        pub stream: ReadStream,
        #[serde(default)]
        pub offset: Option<u64>,
        #[serde(default)]
        pub limit: Option<u32>,
        #[serde(default)]
        pub command_seq: Option<u32>,
        #[serde(default)]
        pub grep: Option<String>,
    }

    /// Paged read response (contract §4).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
    pub struct TerminalReadPage {
        pub text: String,
        pub start: u64,
        pub end: u64,
        pub total_bytes: u64,
        pub eof: bool,
        pub truncated_middle_bytes: u64,
        pub partial_remote_offline: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub notice: Option<String>,
    }

    /// RPC request for `terminal_history_read` (contract §7).
    #[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
    pub struct TerminalHistoryReadReq {
        pub id: TerminalRecordId,
        #[serde(flatten)]
        pub page: TerminalReadPageReq,
        #[serde(default)]
        pub agent_scope: bool,
    }

    /// RPC response for `terminal_history_events` (contract §7).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    pub struct TerminalHistoryEventsResp {
        pub id: TerminalRecordId,
        pub events: Vec<TerminalEvent>,
        pub next_index: u64,
        pub eof: bool,
        pub partial_remote_offline: bool,
    }

    /// Remote fetch seam trait (contract §7 verbatim).
    #[async_trait::async_trait]
    pub trait TerminalRemoteFetcher: Send + Sync {
        async fn read_remote_page(
            &self,
            engine: &str,
            req: &TerminalHistoryReadReq,
        ) -> Result<TerminalReadPage, String>;

        async fn read_remote_events(
            &self,
            engine: &str,
            id: &TerminalRecordId,
            after_index: Option<u64>,
            limit: Option<u32>,
            agent_scope: bool,
        ) -> Result<TerminalHistoryEventsResp, String>;

        async fn delete_remote(
            &self,
            engine: &str,
            id: &TerminalRecordId,
        ) -> Result<bool, String>;
    }
}

pub use mirror::{
    Actor, OscMarkKind, ReadStream, TerminalEvent, TerminalHistoryEventsResp,
    TerminalHistoryReadReq, TerminalReadPage, TerminalReadPageReq, TerminalRecordId,
    TerminalRemoteFetcher,
};

/// Default LRU disk budget for `<data_dir>/terminals/.remote-cache/` (128 MiB,
/// design doc 232 §4.2).
pub const DEFAULT_REMOTE_CACHE_BYTES: u64 = 128 * 1024 * 1024;

/// Default page size for offline summary slicing (16 KiB, contract §4).
const DEFAULT_PAGE_LIMIT: u32 = 16 * 1024;

/// Max page size for offline summary slicing (64 KiB, contract §4).
const MAX_PAGE_LIMIT: u32 = 64 * 1024;

/// Canonical directory for the remote terminal read-through cache:
/// `<data_dir>/terminals/.remote-cache`.
pub fn remote_cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("terminals").join(".remote-cache")
}

/// Replicated metadata snapshot consulted by [`MeshTerminalFetcher`] to decide
/// whether a remote terminal is settled (cacheable) and to serve offline
/// summaries while enforcing `agent_visible` privacy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicatedTerminalInfo {
    /// True when `state != TerminalState::Running` (safe to cache pages/events).
    pub settled: bool,
    /// Privacy flag replicated from the owning engine (`terminal_records.agent_visible`).
    pub agent_visible: bool,
    /// Bounded scrubbed plain-text summary replicated via `replica::attach`.
    pub plain_summary: String,
    /// Cumulative middle-truncated raw bytes reported on the record.
    pub raw_truncated_bytes: u64,
}

/// Read-only local store hook used by [`MeshTerminalFetcher`] for cache
/// eligibility and offline summary fallback.
///
/// At integration, `Arc<crate::store::Store>` implements this trait via
/// `Store::terminal_get(..., VisibilityScope::Owner)` and
/// `Store::terminal_commands(..., VisibilityScope::Owner)`.
#[async_trait::async_trait]
pub trait TerminalRemoteLookup: Send + Sync {
    /// Fetch replicated metadata for `id` (owner scope), if present locally.
    async fn record_info(&self, id: &TerminalRecordId) -> Option<ReplicatedTerminalInfo>;
    /// Fetch replicated `output_preview` for command `seq` of `id`, if present locally.
    async fn command_output_preview(&self, id: &TerminalRecordId, seq: u32) -> Option<String>;
}

/// Production [`TerminalRemoteFetcher`] over `ALPN_RPC` (`theuth/rpc/1`) with
/// a bounded read-through disk cache and offline summary degradation.
pub struct MeshTerminalFetcher {
    data_dir: PathBuf,
    max_cache_bytes: u64,
    transport_override: Option<Arc<dyn Transport>>,
    local_engine_override: Option<String>,
    lookup: Option<Arc<dyn TerminalRemoteLookup>>,
    /// Per-record last-access monotonic counter / timestamp for deterministic LRU eviction.
    lru_clock: Mutex<LruTracker>,
}

#[derive(Default)]
struct LruTracker {
    seq: u64,
    touched: HashMap<String, u64>,
}

impl LruTracker {
    fn touch(&mut self, ulid: &str) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.touched.insert(ulid.to_owned(), self.seq);
        self.seq
    }

    fn remove(&mut self, ulid: &str) {
        self.touched.remove(ulid);
    }

    fn rank(&self, ulid: &str) -> Option<u64> {
        self.touched.get(ulid).copied()
    }
}

impl MeshTerminalFetcher {
    /// Production fetcher using `rpc_forward::transport()` and a 128 MiB
    /// read-through cache under `<data_dir>/terminals/.remote-cache/`.
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            max_cache_bytes: DEFAULT_REMOTE_CACHE_BYTES,
            transport_override: None,
            local_engine_override: None,
            lookup: None,
            lru_clock: Mutex::new(LruTracker::default()),
        }
    }

    /// Test / loopback constructor pinned to an explicit `Transport` and local
    /// engine name.
    pub fn with_transport(
        data_dir: PathBuf,
        local_engine: impl Into<String>,
        transport: Arc<dyn Transport>,
    ) -> Self {
        Self {
            data_dir,
            max_cache_bytes: DEFAULT_REMOTE_CACHE_BYTES,
            transport_override: Some(transport),
            local_engine_override: Some(local_engine.into()),
            lookup: None,
            lru_clock: Mutex::new(LruTracker::default()),
        }
    }

    /// Attach a replicated-record lookup backend for cache eligibility and
    /// offline summary degradation.
    pub fn with_lookup(mut self, lookup: Arc<dyn TerminalRemoteLookup>) -> Self {
        self.lookup = Some(lookup);
        self
    }

    /// Override the `.remote-cache/` LRU disk cap in bytes (`0` disables disk caching).
    pub fn with_cache_budget(mut self, max_cache_bytes: u64) -> Self {
        self.max_cache_bytes = max_cache_bytes;
        self
    }

    /// Root directory of the read-through cache.
    pub fn cache_dir(&self) -> PathBuf {
        remote_cache_dir(&self.data_dir)
    }

    /// Current total bytes stored across `<data_dir>/terminals/.remote-cache/`.
    pub fn cache_bytes(&self) -> u64 {
        dir_size_recursive(&self.cache_dir())
    }

    async fn transport(&self) -> Option<Arc<dyn Transport>> {
        match &self.transport_override {
            Some(t) => Some(Arc::clone(t)),
            None => forward::transport().await,
        }
    }

    async fn resolve_peer(&self, engine: &str) -> Option<PeerId> {
        let engine = engine.trim();
        if engine.is_empty() || engine == "local" {
            return None;
        }
        if self.local_engine_override.as_deref() == Some(engine) {
            return None;
        }
        if self.transport_override.is_some() {
            return Some(PeerId(engine.to_owned()));
        }
        resolve_target(Some(engine)).await
    }

    fn cache_entry_path(&self, id: &TerminalRecordId, key_hash: &str) -> Option<PathBuf> {
        // Guard against path traversal: only valid 26-char Crockford Base32 ULIDs.
        if TerminalRecordId::parse(id.as_str()).is_err() {
            return None;
        }
        Some(
            self.cache_dir()
                .join(id.as_str())
                .join(format!("{key_hash}.json")),
        )
    }

    fn read_cached_json<T: serde::de::DeserializeOwned>(
        &self,
        id: &TerminalRecordId,
        key_hash: &str,
    ) -> Option<T> {
        if self.max_cache_bytes == 0 {
            return None;
        }
        let path = self.cache_entry_path(id, key_hash)?;
        let bytes = std::fs::read(&path).ok()?;
        let parsed = serde_json::from_slice::<T>(&bytes).ok()?;
        self.lru_clock.lock().touch(id.as_str());
        touch_mtime(&path);
        Some(parsed)
    }

    fn write_cached_json<T: serde::Serialize>(
        &self,
        id: &TerminalRecordId,
        key_hash: &str,
        value: &T,
    ) {
        if self.max_cache_bytes == 0 {
            return;
        }
        let Some(path) = self.cache_entry_path(id, key_hash) else {
            return;
        };
        let Ok(bytes) = serde_json::to_vec(value) else {
            return;
        };
        if bytes.len() as u64 > self.max_cache_bytes {
            return;
        }
        if let Some(parent) = path.parent() {
            if let Err(e) = create_private_dir(parent) {
                tracing::debug!(error = %e, "remote cache mkdir failed");
                return;
            }
            let tmp = parent.join(format!(".{key_hash}.{}.tmp", uuid::Uuid::new_v4().simple()));
            if std::fs::write(&tmp, &bytes).is_ok() {
                set_private_file(&tmp);
                if std::fs::rename(&tmp, &path).is_ok() {
                    self.lru_clock.lock().touch(id.as_str());
                    self.enforce_cache_budget(id.as_str());
                } else {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }
    }

    /// Purge all cached pages/events for `id`.
    pub fn evict_cached(&self, id: &TerminalRecordId) {
        if TerminalRecordId::parse(id.as_str()).is_err() {
            return;
        }
        let dir = self.cache_dir().join(id.as_str());
        let _ = std::fs::remove_dir_all(&dir);
        self.lru_clock.lock().remove(id.as_str());
    }

    fn enforce_cache_budget(&self, keep_ulid: &str) {
        let root = self.cache_dir();
        let Ok(entries) = std::fs::read_dir(&root) else {
            return;
        };
        let mut dirs: Vec<(String, PathBuf, u64, u64, u128)> = Vec::new();
        let mut total: u64 = 0;

        {
            let lru = self.lru_clock.lock();
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                let size = dir_size_recursive(&path);
                let rank = lru.rank(&name).unwrap_or(0);
                let mtime_ms = latest_mtime_ms(&path);
                total = total.saturating_add(size);
                dirs.push((name, path, size, rank, mtime_ms));
            }
        }

        if total <= self.max_cache_bytes {
            return;
        }

        // Oldest / least-recently-used first (lowest rank, then oldest mtime, then id).
        dirs.sort_by(|a, b| a.3.cmp(&b.3).then_with(|| a.4.cmp(&b.4)).then_with(|| a.0.cmp(&b.0)));

        for (name, path, size, _, _) in dirs {
            if total <= self.max_cache_bytes {
                break;
            }
            if name == keep_ulid {
                continue;
            }
            if std::fs::remove_dir_all(&path).is_ok() {
                total = total.saturating_sub(size);
                self.lru_clock.lock().remove(&name);
            }
        }
    }
}

#[async_trait::async_trait]
impl TerminalRemoteFetcher for MeshTerminalFetcher {
    async fn read_remote_page(
        &self,
        engine: &str,
        req: &TerminalHistoryReadReq,
    ) -> Result<TerminalReadPage, String> {
        let record_info = match &self.lookup {
            Some(l) => l.record_info(&req.id).await,
            None => None,
        };

        // Defense in depth: if we have replicated metadata locally and caller is
        // in agent scope, never serve a private owner terminal even from cache.
        if req.agent_scope
            && let Some(ref info) = record_info
            && !info.agent_visible
        {
            return Err("terminal not found".into());
        }

        let is_settled = record_info.as_ref().is_some_and(|i| i.settled);
        let cache_key = page_cache_key(req);

        // Read-through cache hit for settled terminals (strictly scoped by `agent_scope`).
        if is_settled
            && let Some(mut cached) = self.read_cached_json::<TerminalReadPage>(&req.id, &cache_key)
        {
            cached.text = tools::secrets::redact(&cached.text).into_owned();
            return Ok(cached);
        }

        let Some(peer) = self.resolve_peer(engine).await else {
            return Err(format!("engine `{engine}` resolved to local engine"));
        };
        let transport = self.transport().await;

        match call_peer_rpc::<TerminalReadPage>(
            transport,
            &peer,
            "terminal_history_read",
            (req,),
            forward::TIMEOUT,
        )
        .await
        {
            Ok(mut page) => {
                page.text = tools::secrets::redact(&page.text).into_owned();
                if is_settled && !page.partial_remote_offline {
                    self.write_cached_json(&req.id, &cache_key, &page);
                }
                Ok(page)
            }
            Err(PeerRpcError::Remote(msg)) => {
                // Reachable peer refused (e.g. `"terminal not found"` on private owner terminal):
                // NEVER fall back to cache or summary.
                Err(msg)
            }
            Err(PeerRpcError::Offline(why)) => {
                // Check cache even if `lookup` was absent (only matching `agent_scope` slot!).
                if let Some(mut cached) =
                    self.read_cached_json::<TerminalReadPage>(&req.id, &cache_key)
                {
                    cached.text = tools::secrets::redact(&cached.text).into_owned();
                    return Ok(cached);
                }
                // Graceful offline degradation to replicated `plain_summary` / `output_preview`.
                if let Some(ref lookup) = self.lookup {
                    let Some(info) = record_info else {
                        return Err(if req.agent_scope {
                            "terminal not found".into()
                        } else {
                            format!("owning engine `{engine}` is offline: {why}")
                        });
                    };
                    if req.agent_scope && !info.agent_visible {
                        return Err("terminal not found".into());
                    }
                    let summary_text = match req.page.command_seq {
                        Some(seq) => lookup
                            .command_output_preview(&req.id, seq)
                            .await
                            .unwrap_or_else(|| info.plain_summary.clone()),
                        None => info.plain_summary.clone(),
                    };
                    return Ok(offline_summary_page(
                        engine,
                        &summary_text,
                        &req.page,
                        info.raw_truncated_bytes,
                    ));
                }
                Err(format!("owning engine `{engine}` is offline: {why}"))
            }
        }
    }

    async fn read_remote_events(
        &self,
        engine: &str,
        id: &TerminalRecordId,
        after_index: Option<u64>,
        limit: Option<u32>,
        agent_scope: bool,
    ) -> Result<TerminalHistoryEventsResp, String> {
        let record_info = match &self.lookup {
            Some(l) => l.record_info(id).await,
            None => None,
        };

        if agent_scope
            && let Some(ref info) = record_info
            && !info.agent_visible
        {
            return Err("terminal not found".into());
        }

        let is_settled = record_info.as_ref().is_some_and(|i| i.settled);
        let cache_key = events_cache_key(after_index, limit, agent_scope);

        if is_settled
            && let Some(cached) =
                self.read_cached_json::<TerminalHistoryEventsResp>(id, &cache_key)
        {
            return Ok(cached);
        }

        let Some(peer) = self.resolve_peer(engine).await else {
            return Err(format!("engine `{engine}` resolved to local engine"));
        };
        let transport = self.transport().await;

        match call_peer_rpc::<TerminalHistoryEventsResp>(
            transport,
            &peer,
            "terminal_history_events",
            (id, after_index, limit, Some(agent_scope)),
            forward::TIMEOUT,
        )
        .await
        {
            Ok(resp) => {
                if is_settled && !resp.partial_remote_offline {
                    self.write_cached_json(id, &cache_key, &resp);
                }
                Ok(resp)
            }
            Err(PeerRpcError::Remote(msg)) => Err(msg),
            Err(PeerRpcError::Offline(why)) => {
                if let Some(cached) =
                    self.read_cached_json::<TerminalHistoryEventsResp>(id, &cache_key)
                {
                    return Ok(cached);
                }
                if self.lookup.is_some() {
                    let Some(info) = record_info else {
                        return Err(if agent_scope {
                            "terminal not found".into()
                        } else {
                            format!("owning engine `{engine}` is offline: {why}")
                        });
                    };
                    if agent_scope && !info.agent_visible {
                        return Err("terminal not found".into());
                    }
                    return Ok(TerminalHistoryEventsResp {
                        id: id.clone(),
                        events: Vec::new(),
                        next_index: after_index.unwrap_or(0),
                        eof: true,
                        partial_remote_offline: true,
                    });
                }
                Err(format!("owning engine `{engine}` is offline: {why}"))
            }
        }
    }

    async fn delete_remote(&self, engine: &str, id: &TerminalRecordId) -> Result<bool, String> {
        self.evict_cached(id);

        let Some(peer) = self.resolve_peer(engine).await else {
            return Err(format!("engine `{engine}` resolved to local engine"));
        };
        let transport = self.transport().await;

        call_peer_rpc::<bool>(
            transport,
            &peer,
            "terminal_history_delete",
            (id,),
            forward::TIMEOUT,
        )
        .await
        .map_err(|e| e.message().to_owned())
    }
}

/// Slice a replicated `plain_summary` (or `output_preview`) into a
/// [`TerminalReadPage`] marked `partial_remote_offline: true` with an explicit
/// offline notice, respecting `offset`, `limit`, `grep`, and read-time secret
/// redaction.
pub fn offline_summary_page(
    engine: &str,
    summary: &str,
    req: &TerminalReadPageReq,
    truncated_middle_bytes: u64,
) -> TerminalReadPage {
    let scrubbed = tools::secrets::redact(summary);
    let filtered = match req.grep.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
        Some(pattern) => filter_lines(&scrubbed, pattern),
        None => scrubbed.into_owned(),
    };

    let total_bytes = filtered.len() as u64;
    let limit = req
        .limit
        .unwrap_or(DEFAULT_PAGE_LIMIT)
        .clamp(1, MAX_PAGE_LIMIT) as u64;

    let (start_usize, end_usize) = if total_bytes == 0 {
        (0usize, 0usize)
    } else if let Some(off) = req.offset {
        let mut s = (off.min(total_bytes)) as usize;
        while s < filtered.len() && !filtered.is_char_boundary(s) {
            s += 1;
        }
        let mut e = ((s as u64).saturating_add(limit).min(total_bytes)) as usize;
        while e > s && !filtered.is_char_boundary(e) {
            e -= 1;
        }
        (s, e)
    } else {
        // Tail page when `offset` is omitted.
        let mut s = total_bytes.saturating_sub(limit) as usize;
        while s < filtered.len() && !filtered.is_char_boundary(s) {
            s += 1;
        }
        (s, filtered.len())
    };

    let slice = filtered[start_usize..end_usize].to_owned();
    let start = start_usize as u64;
    let end = end_usize as u64;

    TerminalReadPage {
        text: slice,
        start,
        end,
        total_bytes,
        eof: end >= total_bytes,
        truncated_middle_bytes,
        partial_remote_offline: true,
        notice: Some(format!(
            "owning engine {engine} is offline; showing replicated summary"
        )),
    }
}

fn filter_lines(text: &str, pattern: &str) -> String {
    let regex = pattern
        .strip_prefix('/')
        .and_then(|s| s.strip_suffix('/'))
        .filter(|inner| !inner.is_empty())
        .and_then(|inner| regex::Regex::new(inner).ok());
    let needle_lower = pattern.to_ascii_lowercase();

    let mut out = String::new();
    for (idx, line) in text.lines().enumerate() {
        let matched = match &regex {
            Some(re) => re.is_match(line),
            None => line.to_ascii_lowercase().contains(&needle_lower),
        };
        if matched {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("{}: {}", idx + 1, line));
        }
    }
    out
}

fn page_cache_key(req: &TerminalHistoryReadReq) -> String {
    let mut h = Sha256::new();
    h.update(b"page|");
    h.update(if req.agent_scope { b"agent|" } else { b"owner|" });
    h.update(match req.page.stream {
        ReadStream::Plain => b"plain|",
        ReadStream::Raw => b"raw|",
    });
    h.update(
        req.page
            .offset
            .map(|o| o.to_string())
            .unwrap_or_else(|| "tail".into())
            .as_bytes(),
    );
    h.update(b"|");
    h.update(
        req.page
            .limit
            .map(|l| l.to_string())
            .unwrap_or_else(|| "def".into())
            .as_bytes(),
    );
    h.update(b"|");
    h.update(
        req.page
            .command_seq
            .map(|s| s.to_string())
            .unwrap_or_default()
            .as_bytes(),
    );
    h.update(b"|");
    if let Some(ref g) = req.page.grep {
        h.update(g.as_bytes());
    }
    hex::encode(h.finalize())
}

fn events_cache_key(after_index: Option<u64>, limit: Option<u32>, agent_scope: bool) -> String {
    let mut h = Sha256::new();
    h.update(b"events|");
    h.update(if agent_scope { b"agent|" } else { b"owner|" });
    h.update(
        after_index
            .map(|i| i.to_string())
            .unwrap_or_else(|| "0".into())
            .as_bytes(),
    );
    h.update(b"|");
    h.update(
        limit
            .map(|l| l.to_string())
            .unwrap_or_else(|| "def".into())
            .as_bytes(),
    );
    hex::encode(h.finalize())
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn set_private_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

fn touch_mtime(path: &Path) {
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn dir_size_recursive(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total = total.saturating_add(dir_size_recursive(&p));
        } else if let Ok(meta) = entry.metadata() {
            let name = entry.file_name();
            if !name.to_string_lossy().ends_with(".tmp") {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn latest_mtime_ms(dir: &Path) -> u128 {
    let mut latest = dir
        .metadata()
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(t) = entry.metadata().and_then(|m| m.modified())
                && let Ok(d) = t.duration_since(UNIX_EPOCH)
            {
                latest = latest.max(d.as_millis());
            }
        }
    }
    latest
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use super::*;

    struct FakeLookup {
        records: Mutex<HashMap<String, ReplicatedTerminalInfo>>,
        commands: Mutex<HashMap<(String, u32), String>>,
    }

    impl FakeLookup {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                records: Mutex::new(HashMap::new()),
                commands: Mutex::new(HashMap::new()),
            })
        }

        fn put(&self, id: &TerminalRecordId, info: ReplicatedTerminalInfo) {
            self.records.lock().insert(id.as_str().to_owned(), info);
        }

        fn put_cmd(&self, id: &TerminalRecordId, seq: u32, preview: &str) {
            self.commands
                .lock()
                .insert((id.as_str().to_owned(), seq), preview.to_owned());
        }
    }

    #[async_trait::async_trait]
    impl TerminalRemoteLookup for FakeLookup {
        async fn record_info(&self, id: &TerminalRecordId) -> Option<ReplicatedTerminalInfo> {
            self.records.lock().get(id.as_str()).cloned()
        }

        async fn command_output_preview(&self, id: &TerminalRecordId, seq: u32) -> Option<String> {
            self.commands
                .lock()
                .get(&(id.as_str().to_owned(), seq))
                .cloned()
        }
    }

    #[test]
    fn offline_summary_page_handles_tail_offset_grep_and_notice() {
        let summary = "line 1 ok\nline 2 ERROR boom\nline 3 done";
        let tail = offline_summary_page(
            "remote-box",
            summary,
            &TerminalReadPageReq {
                limit: Some(11),
                ..Default::default()
            },
            42,
        );
        assert!(tail.partial_remote_offline);
        assert_eq!(tail.text, "line 3 done");
        assert!(tail.eof);
        assert_eq!(tail.truncated_middle_bytes, 42);
        assert_eq!(
            tail.notice.as_deref(),
            Some("owning engine remote-box is offline; showing replicated summary")
        );

        let grepped = offline_summary_page(
            "remote-box",
            summary,
            &TerminalReadPageReq {
                grep: Some("/ERROR/".into()),
                ..Default::default()
            },
            0,
        );
        assert_eq!(grepped.text, "2: line 2 ERROR boom");
        assert!(grepped.partial_remote_offline);
    }

    #[tokio::test]
    async fn terminal_mesh_offline_degradation_respects_agent_privacy() {
        let dir = tempfile::tempdir().unwrap();
        let nodes = crate::communication::mesh::loopback::nodes(&["local"]);
        let lookup = FakeLookup::new();

        let private_id = TerminalRecordId::generate();
        lookup.put(
            &private_id,
            ReplicatedTerminalInfo {
                settled: true,
                agent_visible: false,
                plain_summary: "PRIVATE OWNER SECRET OUTPUT".into(),
                raw_truncated_bytes: 0,
            },
        );
        let shared_id = TerminalRecordId::generate();
        lookup.put(
            &shared_id,
            ReplicatedTerminalInfo {
                settled: true,
                agent_visible: true,
                plain_summary: "SHARED SUMMARY LINE".into(),
                raw_truncated_bytes: 0,
            },
        );
        lookup.put_cmd(&shared_id, 2, "CMD 2 PREVIEW");

        let fetcher = MeshTerminalFetcher::with_transport(
            dir.path().to_path_buf(),
            "local",
            nodes[0].clone(),
        )
        .with_lookup(lookup);

        // Agent scope on offline private owner terminal => `"terminal not found"`.
        let err = fetcher
            .read_remote_page(
                "offline-peer",
                &TerminalHistoryReadReq {
                    id: private_id.clone(),
                    page: TerminalReadPageReq::default(),
                    agent_scope: true,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err, "terminal not found");

        // Owner scope on offline private owner terminal => replicated summary with offline flag.
        let owner_page = fetcher
            .read_remote_page(
                "offline-peer",
                &TerminalHistoryReadReq {
                    id: private_id,
                    page: TerminalReadPageReq::default(),
                    agent_scope: false,
                },
            )
            .await
            .unwrap();
        assert!(owner_page.partial_remote_offline);
        assert_eq!(owner_page.text, "PRIVATE OWNER SECRET OUTPUT");

        // Agent scope on offline shared terminal with `command_seq` => replicated command preview.
        let cmd_page = fetcher
            .read_remote_page(
                "offline-peer",
                &TerminalHistoryReadReq {
                    id: shared_id,
                    page: TerminalReadPageReq {
                        command_seq: Some(2),
                        ..Default::default()
                    },
                    agent_scope: true,
                },
            )
            .await
            .unwrap();
        assert!(cmd_page.partial_remote_offline);
        assert_eq!(cmd_page.text, "CMD 2 PREVIEW");
    }
}
