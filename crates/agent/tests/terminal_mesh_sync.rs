//! Two-engine loopback mesh tests for design doc 232 Phase 3:
//! - On-demand full transcript, events, and delete forwarding over `ALPN_RPC`
//!   (`theuth/rpc/1`).
//! - Bounded read-through disk cache under `<data_dir>/terminals/.remote-cache/<ulid>/`
//!   with LRU eviction and strict owner/agent scope isolation.
//! - Offline graceful degradation to replicated `plain_summary` / `output_preview`
//!   with `partial_remote_offline: true`.
//! - Cross-engine `agent_visible` privacy enforcement.
//! - Full L1+L3+L4 Store + `replica::attach` + peer FTS5 test gated with
//!   `#[ignore = "232: enable after integration"]` until L1 and L3 merge.

#![cfg(not(target_os = "ios"))]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use agent::rpc_forward as forward;
use agent::terminal_mesh::{
    Actor, MeshTerminalFetcher, ReadStream, RemoteFetchError, ReplicatedTerminalInfo,
    TerminalEvent, TerminalHistoryEventsResp, TerminalHistoryReadReq, TerminalReadPage,
    TerminalReadPageReq, TerminalRecordId, TerminalRemoteFetcher, TerminalRemoteLookup,
};
use jsonrpsee::Methods;
use parking_lot::Mutex;
use replica::{ByteStream, PeerEvent, PeerId, Transport};
use runtime::Runtime;
use tokio::sync::{broadcast, mpsc};

type Inbound = (PeerId, Box<dyn ByteStream>);

/// Switchable two-node loopback `Transport` (`ALPN_RPC` over `tokio::io::duplex`)
/// so tests can cut the link mid-test to exercise caching and offline fallback.
struct Switch {
    inboxes: Mutex<HashMap<PeerId, mpsc::UnboundedSender<Inbound>>>,
    online: AtomicBool,
}

impl Switch {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inboxes: Mutex::new(HashMap::new()),
            online: AtomicBool::new(true),
        })
    }

    fn set_online(&self, up: bool) {
        self.online.store(up, Ordering::SeqCst);
    }
}

struct LoopTransport {
    me: PeerId,
    switch: Arc<Switch>,
    inbox: tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>,
    events: broadcast::Sender<PeerEvent>,
}

impl LoopTransport {
    fn pair(a: &str, b: &str) -> (Arc<Switch>, Arc<Self>, Arc<Self>) {
        let switch = Switch::new();
        let na = Self::attach(a, &switch);
        let nb = Self::attach(b, &switch);
        (switch, na, nb)
    }

    fn attach(name: &str, switch: &Arc<Switch>) -> Arc<Self> {
        let me = PeerId(name.to_owned());
        let (tx, rx) = mpsc::unbounded_channel();
        switch.inboxes.lock().insert(me.clone(), tx);
        Arc::new(Self {
            me,
            switch: Arc::clone(switch),
            inbox: tokio::sync::Mutex::new(rx),
            events: broadcast::channel(16).0,
        })
    }
}

#[async_trait::async_trait]
impl Transport for LoopTransport {
    fn peers(&self) -> Vec<PeerId> {
        if !self.switch.online.load(Ordering::SeqCst) {
            return Vec::new();
        }
        self.switch
            .inboxes
            .lock()
            .keys()
            .filter(|p| **p != self.me)
            .cloned()
            .collect()
    }

    async fn open(&self, peer: &PeerId, _alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
        anyhow::ensure!(
            self.switch.online.load(Ordering::SeqCst),
            "peer {} is offline",
            peer
        );
        let (mine, theirs) = tokio::io::duplex(1 << 20);
        let to = self
            .switch
            .inboxes
            .lock()
            .get(peer)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no such peer"))?;
        to.send((self.me.clone(), Box::new(theirs)))
            .map_err(|_| anyhow::anyhow!("peer gone"))?;
        Ok(Box::new(mine))
    }

    async fn accept(&self, _alpn: &str) -> anyhow::Result<Inbound> {
        self.inbox
            .lock()
            .await
            .recv()
            .await
            .ok_or_else(|| anyhow::anyhow!("closed"))
    }

    fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
        self.events.subscribe()
    }
}

#[derive(Clone)]
struct RemoteRecord {
    agent_visible: bool,
    plain: String,
    raw: String,
    events: Vec<TerminalEvent>,
}

struct RemoteBackend {
    records: Mutex<HashMap<String, RemoteRecord>>,
    read_calls: AtomicUsize,
}

impl RemoteBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            records: Mutex::new(HashMap::new()),
            read_calls: AtomicUsize::new(0),
        })
    }

    fn insert(&self, id: &TerminalRecordId, rec: RemoteRecord) {
        self.records.lock().insert(id.as_str().to_owned(), rec);
    }

    fn rpc_methods(self: &Arc<Self>) -> Methods {
        let mut module = jsonrpsee::RpcModule::new(Arc::clone(self));
        module
            .register_async_method("terminal_history_read", |params, ctx, _| async move {
                let (req,): (TerminalHistoryReadReq,) = params.parse()?;
                ctx.read_calls.fetch_add(1, Ordering::SeqCst);
                let map = ctx.records.lock();
                let Some(rec) = map.get(req.id.as_str()) else {
                    return Err(rpc_core::failed("terminal not found"));
                };
                if req.agent_scope && !rec.agent_visible {
                    return Err(rpc_core::failed("terminal not found"));
                }
                let src = match req.page.stream {
                    ReadStream::Plain => &rec.plain,
                    ReadStream::Raw => &rec.raw,
                };
                let total = src.len() as u64;
                Ok(TerminalReadPage {
                    text: src.clone(),
                    start: 0,
                    end: total,
                    total_bytes: total,
                    eof: true,
                    truncated_middle_bytes: 0,
                    partial_remote_offline: false,
                    notice: None,
                })
            })
            .unwrap();

        module
            .register_async_method("terminal_history_events", |params, ctx, _| async move {
                let (id, after_index, limit, agent_scope): (
                    TerminalRecordId,
                    Option<u64>,
                    Option<u32>,
                    Option<bool>,
                ) = params.parse()?;
                let map = ctx.records.lock();
                let Some(rec) = map.get(id.as_str()) else {
                    return Err(rpc_core::failed("terminal not found"));
                };
                if agent_scope.unwrap_or(false) && !rec.agent_visible {
                    return Err(rpc_core::failed("terminal not found"));
                }
                let start = after_index.unwrap_or(0) as usize;
                let take = limit.unwrap_or(100) as usize;
                let slice: Vec<_> = rec.events.iter().skip(start).take(take).cloned().collect();
                let next_index = (start + slice.len()) as u64;
                let eof = next_index as usize >= rec.events.len();
                Ok(TerminalHistoryEventsResp {
                    id,
                    events: slice,
                    next_index,
                    eof,
                    partial_remote_offline: false,
                })
            })
            .unwrap();

        module
            .register_async_method("terminal_history_delete", |params, ctx, _| async move {
                let (id,): (TerminalRecordId,) = params.parse()?;
                let removed = ctx.records.lock().remove(id.as_str()).is_some();
                Ok::<bool, jsonrpsee::types::ErrorObjectOwned>(removed)
            })
            .unwrap();

        module.into()
    }
}

struct MockReplicatedLookup {
    records: Mutex<HashMap<String, ReplicatedTerminalInfo>>,
    commands: Mutex<HashMap<(String, u32), String>>,
}

impl MockReplicatedLookup {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            records: Mutex::new(HashMap::new()),
            commands: Mutex::new(HashMap::new()),
        })
    }

    fn put(&self, id: &TerminalRecordId, info: ReplicatedTerminalInfo) {
        self.records.lock().insert(id.as_str().to_owned(), info);
    }

    #[allow(dead_code)]
    fn put_cmd(&self, id: &TerminalRecordId, seq: u32, preview: &str) {
        self.commands
            .lock()
            .insert((id.as_str().to_owned(), seq), preview.to_owned());
    }
}

#[async_trait::async_trait]
impl TerminalRemoteLookup for MockReplicatedLookup {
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

#[tokio::test]
async fn mesh_fetches_full_transcript_events_and_delete_over_alpn_rpc() {
    let dir = tempfile::tempdir().unwrap();
    let remote_rt = Runtime::new(Default::default(), dir.path().join("remote"));
    let (switch, local_tp, remote_tp) = LoopTransport::pair("engine-a", "engine-b");

    let backend = RemoteBackend::new();
    let tid = TerminalRecordId::generate();
    backend.insert(
        &tid,
        RemoteRecord {
            agent_visible: true,
            plain: "FULL REMOTE TRANSCRIPT LINE 1\nFULL REMOTE TRANSCRIPT LINE 2\n".into(),
            raw: "\x1b[32mFULL REMOTE TRANSCRIPT LINE 1\x1b[0m\n".into(),
            events: vec![
                TerminalEvent::Input {
                    at_ms: 1000,
                    actor: Actor::Owner,
                    text: Some("cargo test".into()),
                    keys: Vec::new(),
                    suppressed_echo_off: false,
                    raw_offset: 0,
                },
                TerminalEvent::Exit {
                    at_ms: 2000,
                    exit: "exited 0".into(),
                    raw_offset: 42,
                },
            ],
        },
    );

    let lookup = MockReplicatedLookup::new();
    lookup.put(
        &tid,
        ReplicatedTerminalInfo {
            settled: true,
            agent_visible: true,
            plain_summary: "TRUNCATED SUMMARY".into(),
            raw_truncated_bytes: 0,
        },
    );

    let serve_task = tokio::spawn(forward::serve(
        remote_rt.clone(),
        remote_tp,
        backend.rpc_methods(),
    ));

    let fetcher = MeshTerminalFetcher::with_transport(
        dir.path().join("local"),
        "engine-a",
        local_tp,
    )
    .with_lookup(lookup);

    // 1. Plain read over ALPN_RPC returns full transcript (not summary).
    let plain = fetcher
        .read_remote_page(
            "engine-b",
            &TerminalHistoryReadReq {
                id: tid.clone(),
                page: TerminalReadPageReq {
                    stream: ReadStream::Plain,
                    ..Default::default()
                },
                agent_scope: false,
            },
        )
        .await
        .expect("remote plain read");
    assert!(!plain.partial_remote_offline);
    assert!(plain.text.contains("FULL REMOTE TRANSCRIPT LINE 2"));

    // 2. Raw read over ALPN_RPC preserves ANSI escapes.
    let raw = fetcher
        .read_remote_page(
            "engine-b",
            &TerminalHistoryReadReq {
                id: tid.clone(),
                page: TerminalReadPageReq {
                    stream: ReadStream::Raw,
                    ..Default::default()
                },
                agent_scope: false,
            },
        )
        .await
        .expect("remote raw read");
    assert!(raw.text.contains("\x1b[32m"));

    // 3. Events read over ALPN_RPC returns actor-attributed events.
    let evs = fetcher
        .read_remote_events("engine-b", &tid, None, Some(10), true)
        .await
        .expect("remote events");
    assert!(!evs.partial_remote_offline);
    assert_eq!(evs.events.len(), 2);
    assert!(evs.eof);

    // Cache directory now holds the settled entries.
    assert!(fetcher.cache_dir().join(tid.as_str()).is_dir());

    // 4. Delete forwards to engine-b AND purges local `.remote-cache/<ulid>/`.
    assert!(fetcher.delete_remote("engine-b", &tid).await.unwrap());
    assert!(!fetcher.cache_dir().join(tid.as_str()).exists());

    // Subsequent read fails with `"terminal not found"`.
    switch.set_online(true);
    let err = fetcher
        .read_remote_page(
            "engine-b",
            &TerminalHistoryReadReq {
                id: tid,
                page: TerminalReadPageReq::default(),
                agent_scope: false,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, RemoteFetchError::Remote(msg) if msg.contains("terminal not found")),
        "got: {err:?}"
    );

    remote_rt.shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), serve_task).await;
}

#[tokio::test]
async fn mesh_read_through_cache_lru_and_privacy_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let remote_rt = Runtime::new(Default::default(), dir.path().join("remote"));
    let (switch, local_tp, remote_tp) = LoopTransport::pair("engine-a", "engine-b");

    let backend = RemoteBackend::new();
    let lookup = MockReplicatedLookup::new();

    // Private owner terminal (settled, agent_visible = false).
    let private_id = TerminalRecordId::generate();
    backend.insert(
        &private_id,
        RemoteRecord {
            agent_visible: false,
            plain: "OWNER PRIVATE FULL LOG".into(),
            raw: "OWNER PRIVATE FULL LOG".into(),
            events: Vec::new(),
        },
    );
    lookup.put(
        &private_id,
        ReplicatedTerminalInfo {
            settled: true,
            agent_visible: false,
            plain_summary: "OWNER PRIVATE SUMMARY".into(),
            raw_truncated_bytes: 0,
        },
    );

    // Running terminal (settled = false): must NOT be cached.
    let running_id = TerminalRecordId::generate();
    backend.insert(
        &running_id,
        RemoteRecord {
            agent_visible: true,
            plain: "LIVE OUTPUT V1".into(),
            raw: "LIVE OUTPUT V1".into(),
            events: Vec::new(),
        },
    );
    lookup.put(
        &running_id,
        ReplicatedTerminalInfo {
            settled: false,
            agent_visible: true,
            plain_summary: "RUNNING SUMMARY".into(),
            raw_truncated_bytes: 0,
        },
    );

    let serve_task = tokio::spawn(forward::serve(
        remote_rt.clone(),
        remote_tp,
        backend.rpc_methods(),
    ));

    let fetcher = MeshTerminalFetcher::with_transport(
        dir.path().join("local"),
        "engine-a",
        local_tp,
    )
    .with_lookup(Arc::clone(&lookup) as Arc<dyn TerminalRemoteLookup>);

    // Owner fetches private terminal while online => populates owner-scoped cache.
    let owner_live = fetcher
        .read_remote_page(
            "engine-b",
            &TerminalHistoryReadReq {
                id: private_id.clone(),
                page: TerminalReadPageReq::default(),
                agent_scope: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(owner_live.text, "OWNER PRIVATE FULL LOG");
    assert_eq!(backend.read_calls.load(Ordering::SeqCst), 1);

    // Agent attempts to read private terminal while online => denied (never leaks owner cache!).
    let agent_err = fetcher
        .read_remote_page(
            "engine-b",
            &TerminalHistoryReadReq {
                id: private_id.clone(),
                page: TerminalReadPageReq::default(),
                agent_scope: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(agent_err, RemoteFetchError::Remote("terminal not found".into()));

    // Fetch running terminal while online (not cached).
    let live_running = fetcher
        .read_remote_page(
            "engine-b",
            &TerminalHistoryReadReq {
                id: running_id.clone(),
                page: TerminalReadPageReq::default(),
                agent_scope: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(live_running.text, "LIVE OUTPUT V1");
    assert!(!fetcher.cache_dir().join(running_id.as_str()).exists());

    // Now take engine-b OFFLINE.
    switch.set_online(false);

    // Owner re-read of settled private terminal succeeds from read-through cache!
    let owner_cached = fetcher
        .read_remote_page(
            "engine-b",
            &TerminalHistoryReadReq {
                id: private_id.clone(),
                page: TerminalReadPageReq::default(),
                agent_scope: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(owner_cached.text, "OWNER PRIVATE FULL LOG");
    assert!(!owner_cached.partial_remote_offline);

    // Agent read of private terminal while offline STILL returns `"terminal not found"`.
    let agent_offline_err = fetcher
        .read_remote_page(
            "engine-b",
            &TerminalHistoryReadReq {
                id: private_id,
                page: TerminalReadPageReq::default(),
                agent_scope: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        agent_offline_err,
        RemoteFetchError::Remote("terminal not found".into())
    );

    // Running terminal (not cached) degrades gracefully to replicated `plain_summary`.
    let running_offline = fetcher
        .read_remote_page(
            "engine-b",
            &TerminalHistoryReadReq {
                id: running_id,
                page: TerminalReadPageReq::default(),
                agent_scope: true,
            },
        )
        .await
        .unwrap();
    assert!(running_offline.partial_remote_offline);
    assert_eq!(running_offline.text, "RUNNING SUMMARY");
    assert!(
        running_offline
            .notice
            .as_deref()
            .unwrap_or("")
            .contains("offline")
    );

    // Test LRU eviction with a small cache budget (fits ~2 entries, evicts oldest on 3rd).
    switch.set_online(true);
    let lru_fetcher = MeshTerminalFetcher::with_transport(
        dir.path().join("lru-cache"),
        "engine-a",
        LoopTransport::attach("engine-a-lru", &switch),
    )
    .with_lookup(Arc::clone(&lookup) as Arc<dyn TerminalRemoteLookup>)
    .with_cache_budget(900);

    let mut ids = Vec::new();
    for i in 0..3 {
        let id = TerminalRecordId::generate();
        let body = format!("RECORD-{i}-{}", "A".repeat(320));
        backend.insert(
            &id,
            RemoteRecord {
                agent_visible: true,
                plain: body.clone(),
                raw: body,
                events: Vec::new(),
            },
        );
        lookup.put(
            &id,
            ReplicatedTerminalInfo {
                settled: true,
                agent_visible: true,
                plain_summary: format!("SUM-{i}"),
                raw_truncated_bytes: 0,
            },
        );
        ids.push(id);
    }

    for id in &ids {
        lru_fetcher
            .read_remote_page(
                "engine-b",
                &TerminalHistoryReadReq {
                    id: id.clone(),
                    page: TerminalReadPageReq::default(),
                    agent_scope: false,
                },
            )
            .await
            .unwrap();
    }

    assert!(
        lru_fetcher.cache_bytes() <= 900,
        "cache bytes {} exceeded budget 900",
        lru_fetcher.cache_bytes()
    );
    // Oldest entry (`ids[0]`) was evicted; newest (`ids[2]`) remains cached.
    assert!(!lru_fetcher.cache_dir().join(ids[0].as_str()).exists());
    assert!(lru_fetcher.cache_dir().join(ids[2].as_str()).exists());

    remote_rt.shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), serve_task).await;
}

/// Full end-to-end two-engine loopback test covering L1 (`Store::terminal_*` +
/// `Store::replicate_records` + peer FTS5 reindex) + L3 (`TerminalHistoryApi` +
/// `terminal_read`) + L4 (`MeshTerminalFetcher`).
///
/// Enable after L1 + L3 + L4 merge at integration.
#[ignore = "232: enable after integration"]
#[tokio::test]
async fn mesh_replicates_records_reindexes_peer_fts_and_preserves_privacy_end_to_end() {
    // Integrator wiring checklist (contract §9 L4 required test):
    // 1. Open two `Store` instances (`engine-a`, `engine-b`) wired with a loopback
    //    `replica::Engine` (`Store::replicate_records()`).
    // 2. Insert on `engine-b`:
    //    - an `AgentPty` (or shared `OwnerPty`) with `agent_visible = true`,
    //      a `TerminalCommand` row (`seq = 1`), and full local `plain.txt` on disk.
    //    - a private `OwnerPty` with `agent_visible = false` and local `plain.txt`.
    // 3. Wait for `replica` batch delivery on `engine-a`; assert:
    //    - `engine-a`'s local FTS5 (`Store::terminal_search(..., VisibilityScope::Owner)`)
    //      finds BOTH records with `is_local_transcript == false`.
    //    - `Store::terminal_search(..., VisibilityScope::Agent)` finds ONLY the
    //      `agent_visible = true` record (private `OwnerPty` stays hidden).
    // 4. Attach `MeshTerminalFetcher` on `engine-a` talking to `engine-b`'s
    //    `TerminalHistoryApi` over `ALPN_RPC`:
    //    - Verify full transcript fetch returns the full `plain.txt` from `engine-b`.
    //    - Verify `terminal_read` (`agent_scope = true`) returns `"terminal not found"`
    //      for the private `OwnerPty`.
    // 5. Cut the loopback link (`engine-b` offline):
    //    - Verify unread remote terminal degrades to replicated `plain_summary`
    //      with `partial_remote_offline == true`.
    //    - Verify previously fetched settled terminal serves from `.remote-cache/`.
    let _ = Duration::from_secs(0);
}
