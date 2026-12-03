//! Two-engine loopback mesh tests for design doc 234 Phase 3:
//! - On-demand full transcript, events, and delete forwarding over `ALPN_RPC`
//!   (`theuth/rpc/1`).
//! - Bounded read-through disk cache under `<data_dir>/terminals/.remote-cache/<ulid>/`
//!   with LRU eviction and strict owner/agent scope isolation.
//! - Offline graceful degradation to replicated `plain_summary` / `output_preview`
//!   with `partial_remote_offline: true`.
//! - Cross-engine `agent_visible` privacy enforcement.
//! - End-to-end two-engine `Store` + `replica::Engine` (`ALPN_RECORDS`) + peer FTS5
//!   reindex + `TerminalReadTool` + `MeshTerminalFetcher` (`ALPN_RPC`) test.

#![cfg(not(target_os = "ios"))]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use agent::rpc_forward as forward;
use agent::rpc_terminals::{
    StoreTerminalBackend, TerminalCommand, TerminalKind, TerminalRecord, TerminalState,
    VisibilityScope,
};
use agent::store::Store;
use tools::terminal_history::plain_txt_path;
use agent::terminal_mesh::{
    Actor, MeshTerminalFetcher, ReadStream, RemoteFetchError, ReplicatedTerminalInfo,
    TerminalEvent, TerminalHistoryEventsResp, TerminalHistoryReadReq, TerminalReadPage,
    TerminalReadPageReq, TerminalRecordId, TerminalRemoteFetcher, TerminalRemoteLookup,
};
use agent::terminal_read::{TerminalReadArgs, TerminalReadMode, TerminalReadResult, TerminalReadTool};
use jsonrpsee::Methods;
use parking_lot::Mutex;
use replica::{ByteStream, PeerEvent, PeerId, Transport};
use runtime::{Runtime, SessionId};
use tokio::sync::{broadcast, mpsc};
use tools::{SessionResources, Tool, ToolCx};

type Inbound = (PeerId, Box<dyn ByteStream>);
type AlpnChannel = (
    mpsc::UnboundedSender<Inbound>,
    Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>>,
);

/// Switchable two-node loopback `Transport` (multiplexed by `(PeerId, alpn)` over
/// `tokio::io::duplex`) so tests can run both `ALPN_RECORDS` and `ALPN_RPC` on the
/// same transport and cut the link mid-test to exercise caching and offline fallback.
struct Switch {
    nodes: Mutex<HashMap<PeerId, broadcast::Sender<PeerEvent>>>,
    channels: Mutex<HashMap<(PeerId, String), AlpnChannel>>,
    online: AtomicBool,
}

impl Switch {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            nodes: Mutex::new(HashMap::new()),
            channels: Mutex::new(HashMap::new()),
            online: AtomicBool::new(true),
        })
    }

    fn channel(&self, peer: &PeerId, alpn: &str) -> AlpnChannel {
        let mut map = self.channels.lock();
        map.entry((peer.clone(), alpn.to_owned()))
            .or_insert_with(|| {
                let (tx, rx) = mpsc::unbounded_channel();
                (tx, Arc::new(tokio::sync::Mutex::new(rx)))
            })
            .clone()
    }

    fn set_online(&self, up: bool) {
        let prev = self.online.swap(up, Ordering::SeqCst);
        if prev == up {
            return;
        }
        let nodes: Vec<(PeerId, broadcast::Sender<PeerEvent>)> = self
            .nodes
            .lock()
            .iter()
            .map(|(p, tx)| (p.clone(), tx.clone()))
            .collect();
        for (me, tx) in &nodes {
            for (other, _) in &nodes {
                if other != me {
                    let ev = if up {
                        PeerEvent::Connected(other.clone())
                    } else {
                        PeerEvent::Disconnected(other.clone())
                    };
                    let _ = tx.send(ev);
                }
            }
        }
    }
}

struct LoopTransport {
    me: PeerId,
    switch: Arc<Switch>,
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
        let (events, _) = broadcast::channel(32);
        switch.nodes.lock().insert(me.clone(), events.clone());
        Arc::new(Self {
            me,
            switch: Arc::clone(switch),
            events,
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
            .nodes
            .lock()
            .keys()
            .filter(|p| **p != self.me)
            .cloned()
            .collect()
    }

    async fn open(&self, peer: &PeerId, alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
        anyhow::ensure!(
            self.switch.online.load(Ordering::SeqCst),
            "peer {} is offline",
            peer
        );
        anyhow::ensure!(
            self.switch.nodes.lock().contains_key(peer),
            "no such peer"
        );
        let (mine, theirs) = tokio::io::duplex(1 << 20);
        let (tx, _) = self.switch.channel(peer, alpn);
        tx.send((self.me.clone(), Box::new(theirs)))
            .map_err(|_| anyhow::anyhow!("peer gone"))?;
        Ok(Box::new(mine))
    }

    async fn accept(&self, alpn: &str) -> anyhow::Result<Inbound> {
        let (_, rx) = self.switch.channel(&self.me, alpn);
        rx.lock()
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

fn store_rpc_methods(store: Store, data_dir: std::path::PathBuf) -> Methods {
    let mut module = jsonrpsee::RpcModule::new((store, data_dir));
    module
        .register_async_method("terminal_history_read", |params, ctx, _| async move {
            let (req,): (TerminalHistoryReadReq,) = params.parse()?;
            let scope = if req.agent_scope {
                VisibilityScope::Agent
            } else {
                VisibilityScope::Owner
            };
            ctx.0
                .terminal_read_page(&ctx.1, &req.id, &req.page, scope)
                .await
                .map_err(|e| rpc_core::failed(e.to_string()))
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
            let scope = if agent_scope.unwrap_or(false) {
                VisibilityScope::Agent
            } else {
                VisibilityScope::Owner
            };
            let (events, next_index, eof) = ctx
                .0
                .terminal_read_events(&ctx.1, &id, after_index, limit, scope)
                .await
                .map_err(|e| rpc_core::failed(e.to_string()))?;
            Ok::<TerminalHistoryEventsResp, jsonrpsee::types::ErrorObjectOwned>(
                TerminalHistoryEventsResp {
                    id,
                    events,
                    next_index,
                    eof,
                    partial_remote_offline: false,
                },
            )
        })
        .unwrap();

    module
        .register_async_method("terminal_history_delete", |params, ctx, _| async move {
            let (id,): (TerminalRecordId,) = params.parse()?;
            ctx.0
                .terminal_delete(&ctx.1, &id)
                .await
                .map_err(|e| rpc_core::failed(e.to_string()))
        })
        .unwrap();

    module.into()
}

/// Full end-to-end two-engine loopback test covering:
/// - `Store::replicate_records_on` (`ALPN_RECORDS`) syncing `terminal_records` and
///   `terminal_commands` together in alphabetical table order without FK errors,
/// - peer FTS5 reindexing on `engine-a` with `is_local_transcript == false`,
/// - `VisibilityScope::Owner` vs `VisibilityScope::Agent` privacy locally and remotely
///   over `ALPN_RPC` (including unshared owner terminal refusal on the owning engine),
/// - `TerminalReadTool` + `MeshTerminalFetcher` full transcript fetch, read-through
///   `.remote-cache/` serving while offline, and offline `plain_summary` degradation.
#[tokio::test]
async fn mesh_replicates_records_reindexes_peer_fts_and_preserves_privacy_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let dir_a = dir.path().join("engine-a");
    let dir_b = dir.path().join("engine-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let store_a = Store::open(
        &dir_a.join("sessions.sqlite"),
        Some(mesh::EngineId("engine-a".into())),
    )
    .await
    .unwrap();
    let store_b = Store::open(
        &dir_b.join("sessions.sqlite"),
        Some(mesh::EngineId("engine-b".into())),
    )
    .await
    .unwrap();

    let rep_a = replica::Engine::open(&dir_a.join("replica.sqlite"))
        .await
        .unwrap();
    let rep_b = replica::Engine::open(&dir_b.join("replica.sqlite"))
        .await
        .unwrap();

    let (_, _handle_a) = store_a.replicate_records_on(&rep_a).await.unwrap();
    let (_, handle_b) = store_b.replicate_records_on(&rep_b).await.unwrap();

    let (switch, tp_a, tp_b) = LoopTransport::pair("engine-a", "engine-b");
    rep_a.register_transport(Arc::clone(&tp_a) as Arc<dyn Transport>);
    rep_b.register_transport(Arc::clone(&tp_b) as Arc<dyn Transport>);

    // 1. Insert records + commands + local plain.txt files on engine-b.
    let sess_b = SessionId::new();
    let public_id = TerminalRecordId::generate();
    let public_full = "FULL ENGINE-B PUBLIC TRANSCRIPT\npublic_mesh_needle line 2\n";
    let public_plain_path = plain_txt_path(&dir_b, &public_id);
    std::fs::create_dir_all(public_plain_path.parent().unwrap()).unwrap();
    std::fs::write(&public_plain_path, public_full).unwrap();

    let public_rec = TerminalRecord {
        id: public_id.clone(),
        kind: TerminalKind::AgentPty,
        opener: TerminalRecord::derive_opener(TerminalKind::AgentPty, Some(sess_b), "engine-b"),
        engine: "engine-b".into(),
        session_id: Some(sess_b),
        job_id: Some("j1".into()),
        call_id: None,
        name: Some("build-box".into()),
        command: "cargo test".into(),
        cwd: "/srv/repo".into(),
        last_cwd: Some("/srv/repo".into()),
        state: TerminalState::Settled,
        exit: Some("exited 0".into()),
        exit_code: Some(0),
        started_ms: 10_000,
        ended_ms: Some(11_000),
        rows: Some(24),
        cols: Some(80),
        agent_visible: true,
        visible_sessions: vec![sess_b],
        pinned: false,
        has_shell_integration: true,
        total_raw_bytes: public_full.len() as u64,
        total_plain_bytes: public_full.len() as u64,
        raw_truncated_bytes: 0,
        raw_head_bytes: 0,
        raw_compressed: false,
        disk_bytes: public_full.len() as u64,
        plain_summary: "SUMMARY public_mesh_needle".into(),
        updated_ms: 11_000,
    };
    store_b.terminal_insert(&public_rec).await.unwrap();

    let public_cmd = TerminalCommand {
        id: TerminalRecordId::generate().as_str().to_owned(),
        terminal_id: public_id.clone(),
        seq: 1,
        command_text: Some("cargo test public_cmd_needle".into()),
        cwd: Some("/srv/repo".into()),
        exit_code: Some(0),
        started_ms: 10_100,
        ended_ms: Some(10_900),
        raw_start: 0,
        raw_end: Some(public_full.len() as u64),
        plain_start: 0,
        plain_end: Some(public_full.len() as u64),
        output_preview: "cmd1 output public_cmd_needle".into(),
    };
    store_b.terminal_command_put(&public_cmd).await.unwrap();

    let unread_id = TerminalRecordId::generate();
    let unread_full = "FULL UNREAD ENGINE-B TRANSCRIPT";
    let unread_plain_path = plain_txt_path(&dir_b, &unread_id);
    std::fs::create_dir_all(unread_plain_path.parent().unwrap()).unwrap();
    std::fs::write(&unread_plain_path, unread_full).unwrap();

    let unread_rec = TerminalRecord {
        id: unread_id.clone(),
        kind: TerminalKind::ShellJob,
        opener: TerminalRecord::derive_opener(TerminalKind::ShellJob, Some(sess_b), "engine-b"),
        engine: "engine-b".into(),
        session_id: Some(sess_b),
        job_id: Some("j2".into()),
        call_id: None,
        name: None,
        command: "make deploy".into(),
        cwd: "/srv/repo".into(),
        last_cwd: None,
        state: TerminalState::Settled,
        exit: Some("exited 0".into()),
        exit_code: Some(0),
        started_ms: 12_000,
        ended_ms: Some(12_500),
        rows: None,
        cols: None,
        agent_visible: true,
        visible_sessions: vec![sess_b],
        pinned: false,
        has_shell_integration: false,
        total_raw_bytes: unread_full.len() as u64,
        total_plain_bytes: unread_full.len() as u64,
        raw_truncated_bytes: 0,
        raw_head_bytes: 0,
        raw_compressed: false,
        disk_bytes: unread_full.len() as u64,
        plain_summary: "UNREAD REMOTE SUMMARY fallback_needle".into(),
        updated_ms: 12_500,
    };
    store_b.terminal_insert(&unread_rec).await.unwrap();

    let private_id = TerminalRecordId::generate();
    let private_full = "FULL PRIVATE OWNER TRANSCRIPT secret_owner_only\n";
    let private_plain_path = plain_txt_path(&dir_b, &private_id);
    std::fs::create_dir_all(private_plain_path.parent().unwrap()).unwrap();
    std::fs::write(&private_plain_path, private_full).unwrap();

    let private_rec = TerminalRecord {
        id: private_id.clone(),
        kind: TerminalKind::OwnerPty,
        opener: TerminalRecord::derive_opener(TerminalKind::OwnerPty, None, "engine-b"),
        engine: "engine-b".into(),
        session_id: None,
        job_id: Some("main".into()),
        call_id: None,
        name: Some("owner-shell".into()),
        command: "zsh".into(),
        cwd: "/Users/owner".into(),
        last_cwd: None,
        state: TerminalState::Settled,
        exit: Some("exited 0".into()),
        exit_code: Some(0),
        started_ms: 13_000,
        ended_ms: Some(13_500),
        rows: Some(24),
        cols: Some(80),
        agent_visible: false,
        visible_sessions: Vec::new(),
        pinned: false,
        has_shell_integration: false,
        total_raw_bytes: private_full.len() as u64,
        total_plain_bytes: private_full.len() as u64,
        raw_truncated_bytes: 0,
        raw_head_bytes: 0,
        raw_compressed: false,
        disk_bytes: private_full.len() as u64,
        plain_summary: "PRIVATE OWNER SUMMARY private_mesh_needle".into(),
        updated_ms: 13_500,
    };
    store_b.terminal_insert(&private_rec).await.unwrap();

    // Flush engine-b's changes together so `terminal_commands` and `terminal_records`
    // replicate in the same batch (exercising alphabetical apply order without FK failure).
    handle_b.flush().await.unwrap();

    // 2. Wait for replication + peer FTS5 reindex on engine-a.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let got_cmds = store_a
            .terminal_commands(&public_id, VisibilityScope::Owner)
            .await
            .unwrap();
        let got_pub_fts = store_a
            .terminal_search("public_cmd_needle", 10, VisibilityScope::Owner)
            .await
            .unwrap();
        let got_priv_fts = store_a
            .terminal_search("private_mesh_needle", 10, VisibilityScope::Owner)
            .await
            .unwrap();
        let got_unread = store_a
            .terminal_get(&unread_id, VisibilityScope::Owner)
            .await
            .unwrap();
        if got_cmds.len() == 1
            && got_pub_fts.hits.len() == 1
            && got_priv_fts.hits.len() == 1
            && got_unread.is_some()
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for two-engine terminal replication + FTS reindex \
             (cmds={}, pub_fts={}, priv_fts={}, unread={})",
            got_cmds.len(),
            got_pub_fts.hits.len(),
            got_priv_fts.hits.len(),
            got_unread.is_some()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 3. Assert peer FTS5 & visibility scope invariants on engine-a.
    let owner_pub = store_a
        .terminal_search("public_cmd_needle", 10, VisibilityScope::Owner)
        .await
        .unwrap();
    assert_eq!(owner_pub.hits.len(), 1);
    assert_eq!(owner_pub.hits[0].id, public_id);
    assert_eq!(owner_pub.hits[0].command_seq, Some(1));
    assert!(!owner_pub.hits[0].is_local_transcript);

    let agent_pub = store_a
        .terminal_search("public_cmd_needle", 10, VisibilityScope::Agent)
        .await
        .unwrap();
    assert_eq!(agent_pub.hits.len(), 1);
    assert_eq!(agent_pub.hits[0].id, public_id);

    let owner_priv = store_a
        .terminal_search("private_mesh_needle", 10, VisibilityScope::Owner)
        .await
        .unwrap();
    assert_eq!(owner_priv.hits.len(), 1);
    assert_eq!(owner_priv.hits[0].id, private_id);
    assert!(!owner_priv.hits[0].is_local_transcript);

    // Private OwnerPty MUST stay hidden from agent search and agent get.
    let agent_priv = store_a
        .terminal_search("private_mesh_needle", 10, VisibilityScope::Agent)
        .await
        .unwrap();
    assert!(agent_priv.hits.is_empty());
    assert!(
        store_a
            .terminal_get(&private_id, VisibilityScope::Agent)
            .await
            .unwrap()
            .is_none()
    );

    // 4. Serve engine-b's Store over ALPN_RPC and attach MeshTerminalFetcher + TerminalReadTool on engine-a.
    let remote_rt = Runtime::new(Default::default(), dir_b.clone());
    let serve_task = tokio::spawn(forward::serve(
        remote_rt.clone(),
        Arc::clone(&tp_b) as Arc<dyn Transport>,
        store_rpc_methods(store_b.clone(), dir_b.clone()),
    ));

    let fetcher = Arc::new(
        MeshTerminalFetcher::with_transport(
            dir_a.clone(),
            "engine-a",
            Arc::clone(&tp_a) as Arc<dyn Transport>,
        )
        .with_lookup(Arc::new(store_a.clone())),
    );
    let backend_a = Arc::new(StoreTerminalBackend::new(store_a.clone()));
    let tool = TerminalReadTool::new(
        dir_a.clone(),
        backend_a,
        Arc::clone(&fetcher) as Arc<dyn TerminalRemoteFetcher>,
    );
    let cx = ToolCx {
        session: SessionId::new(),
        call_id: String::new(),
        quiet: false,
        resources: SessionResources::durable_arc(&dir_a),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    };

    // 4a. `terminal_read` on public_id fetches full plain.txt from engine-b over ALPN_RPC.
    let read_pub = tool
        .call(
            TerminalReadArgs {
                id: public_id.as_str().to_owned(),
                mode: TerminalReadMode::Plain,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            cx.clone(),
        )
        .await
        .unwrap();
    assert!(!read_pub.is_error, "{}", read_pub.content);
    let parsed_pub: TerminalReadResult =
        serde_json::from_value(read_pub.structured.unwrap()).unwrap();
    assert!(parsed_pub.from_remote_engine);
    assert!(!parsed_pub.partial_remote_offline);
    assert_eq!(parsed_pub.text.as_deref(), Some(public_full));
    assert!(fetcher.cache_dir().join(public_id.as_str()).is_dir());

    // 4b. `terminal_read` on private_id returns `"terminal not found"`.
    let read_priv = tool
        .call(
            TerminalReadArgs {
                id: private_id.as_str().to_owned(),
                mode: TerminalReadMode::Plain,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            cx.clone(),
        )
        .await
        .unwrap();
    assert!(read_priv.is_error);
    assert_eq!(read_priv.content, "terminal not found");

    // 4c. Direct remote request bypassing local lookup (no `.with_lookup`) proves the
    // OWNING engine itself rejects `agent_scope: true` on an unshared owner terminal
    // with `RemoteFetchError::Remote("terminal not found")`.
    let raw_fetcher = MeshTerminalFetcher::with_transport(
        dir_a.join("no-lookup"),
        "engine-a",
        Arc::clone(&tp_a) as Arc<dyn Transport>,
    );
    let remote_refusal = raw_fetcher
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
    assert_eq!(
        remote_refusal,
        RemoteFetchError::Remote("terminal not found".into())
    );

    // 4d. Owner scope (`agent_scope: false`) on private_id fetches full transcript over ALPN_RPC.
    let owner_remote = fetcher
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
    assert!(!owner_remote.partial_remote_offline);
    assert_eq!(owner_remote.text, private_full);

    // 5. Cut the loopback link (`engine-b` offline).
    switch.set_online(false);

    // 5a. Previously fetched settled `public_id` serves from `.remote-cache/`.
    let cached_pub = tool
        .call(
            TerminalReadArgs {
                id: public_id.as_str().to_owned(),
                mode: TerminalReadMode::Plain,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            cx.clone(),
        )
        .await
        .unwrap();
    assert!(!cached_pub.is_error, "{}", cached_pub.content);
    let parsed_cached: TerminalReadResult =
        serde_json::from_value(cached_pub.structured.unwrap()).unwrap();
    assert!(!parsed_cached.partial_remote_offline);
    assert_eq!(parsed_cached.text.as_deref(), Some(public_full));

    // 5b. Unread remote `unread_id` degrades gracefully to replicated `plain_summary`.
    let offline_unread = tool
        .call(
            TerminalReadArgs {
                id: unread_id.as_str().to_owned(),
                mode: TerminalReadMode::Plain,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            cx,
        )
        .await
        .unwrap();
    assert!(!offline_unread.is_error, "{}", offline_unread.content);
    let parsed_unread: TerminalReadResult =
        serde_json::from_value(offline_unread.structured.unwrap()).unwrap();
    assert!(parsed_unread.from_remote_engine);
    assert!(parsed_unread.partial_remote_offline);
    assert_eq!(
        parsed_unread.text.as_deref(),
        Some("UNREAD REMOTE SUMMARY fallback_needle")
    );

    // 5c. Private owner terminal under `agent_scope: true` while offline stays denied.
    let offline_priv_err = fetcher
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
        offline_priv_err,
        RemoteFetchError::Remote("terminal not found".into())
    );

    remote_rt.shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), serve_task).await;
    store_a.close().await;
    store_b.close().await;
}
