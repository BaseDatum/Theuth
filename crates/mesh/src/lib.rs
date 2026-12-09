//! Mesh plugin (design doc 67 §4): this engine's iroh endpoint, the paired
//! peer set, the stability-elected hub lease, and what every engine
//! advertises. It implements [`replica::Transport`] on the endpoint and hands
//! it to the replica plugin; every other plugin reaches peers through that.
//!
//! Public surface consumed by other plugins:
//! - commands on the [`MESH_ACTOR`] actor ([`Mesh`]): [`Status`], [`AddPeer`],
//!   [`RemovePeer`], [`SetHubPref`], [`PairingString`], [`ListStats`], [`Subscribe`];
//!   183 Phase 2: [`Nearby`], [`NearbyWatch`], [`PairNearby`], [`PairAnswer`],
//!   [`SetMessaging`], [`SetNearby`], [`Rename`], [`PreviewUnpair`], [`RotateVault`]
//! - events: [`MeshEvent`] (bus + [`Subscribe`])
//!
//! 183 Phase 2 module split: Nearby and the pairing ceremony live in `nearby.rs`, the
//! vault-key frames, keyring and rotation hooks in `keys.rs`; `net.rs` and this file only
//! call into them.

pub mod config;
pub mod identity;
#[cfg(target_os = "ios")]
mod ios_impl;
#[cfg(not(target_os = "ios"))]
mod keys;
pub mod lease;
#[cfg(not(target_os = "ios"))]
pub mod nearby;
#[cfg(target_os = "ios")]
#[path = "nearby_ios.rs"]
pub mod nearby;
#[cfg(not(target_os = "ios"))]
pub mod net;
#[cfg(target_os = "ios")]
#[path = "net_ios.rs"]
pub mod net;
pub mod pairing;
/// Provider-owned helpers used by RPC method owners.
pub mod rpc_support;
pub mod share;
pub mod stats;
pub mod store;
pub mod tools;
pub mod types;

use std::collections::HashMap;
#[cfg(not(target_os = "ios"))]
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(target_os = "ios"))]
use std::sync::Mutex;
use std::time::Duration;

#[cfg(not(target_os = "ios"))]
use futures::StreamExt as _;
#[cfg(not(target_os = "ios"))]
use iroh_gossip::TopicId;
#[cfg(not(target_os = "ios"))]
use iroh_gossip::api::Event as GossipEvent;
use kameo::actor::ActorRef;
#[cfg(not(target_os = "ios"))]
use kameo::actor::Spawn;
#[cfg(not(target_os = "ios"))]
use kameo::message::{Context, Message};
#[cfg(not(target_os = "ios"))]
use kameo::reply::DelegatedReply;
use runtime::Runtime;
use serde::{Deserialize, Serialize};
#[cfg(not(target_os = "ios"))]
use sha2::Digest as _;
use tokio::sync::broadcast;
#[cfg(not(target_os = "ios"))]
use tokio_util::sync::CancellationToken;

pub use config::MeshConfig;
#[cfg(not(target_os = "ios"))]
pub use iroh;
pub use net::ALPN_MESH;
#[cfg(not(target_os = "ios"))]
pub use net::WindowAlpn;
pub use types::{
    Accelerator, AlpnTraffic, DocsGateState, EngineClass, EngineId, EngineStats, HubPref,
    LeaseState, MeshEvent, MeshLease, MeshPeers, MeshStatus, NearbyEngine, PairCeremony, Peer,
    PeerEvent, PeerId, PeerPath, QuarantinedPeer, RelayState, UnpairPreview,
};

#[cfg(not(target_os = "ios"))]
use crate::identity::now_ms;
#[cfg(not(target_os = "ios"))]
use crate::lease::Candidate;
use crate::net::Net;

/// Registry name of the [`Mesh`] actor.
pub const MESH_ACTOR: &str = "mesh";

/// Sqlite file under `data_dir` (67 §4).
pub const DB: &str = "mesh.sqlite";

/// How long the start-up rows wait for the replica plugin before they are written local-only.
#[cfg(not(target_os = "ios"))]
const ATTACH_WAIT: Duration = Duration::from_secs(10);

/// 182 S9: how long past `lapse` a just-started engine follows an elder holder.
#[cfg(not(target_os = "ios"))]
const RESTART_HOLD_MS: u64 = 30_000;

/// Directory under `data_dir` holding the endpoint identity (67 §4.1).
pub const DIR: &str = "mesh";

/// 184 §8.1: the docs schema this build speaks on `theuth/docs/1` (1 = the 69 docs as built; 2 =
/// homes, tags 10-14), advertised in the control connection's `DocsSchema` frame.
pub const DOCS_SCHEMA: u32 = 2;

/// 184 §8.1 (Sky Q5): a paired engine last heard this long ago or more stops counting for the
/// docs gate's floor.
pub const DOCS_STALE_MS: u64 = 7 * 86_400_000;

/// 184 §8.1: the floor over this engine's paired set: every peer heard (or, never heard, first
/// listed) less than [`DOCS_STALE_MS`] ago advertises `docs_schema >= DOCS_SCHEMA`. A counted peer
/// never heard counts as 0 (off until heard); one with no row at all fails.
#[cfg(any(not(target_os = "ios"), test))]
pub(crate) fn docs_floor(peers: &[EngineId], seen: &[store::DocsSeen], now: u64) -> bool {
    peers
        .iter()
        .all(|p| match seen.iter().find(|s| &s.id == p) {
            Some(s) => {
                s.docs_schema >= DOCS_SCHEMA
                    || now.saturating_sub(s.heard_ms.unwrap_or(s.first_ms)) >= DOCS_STALE_MS
            }
            None => false,
        })
}

/// 184 §8.1, fail-closed: homes are on only when this engine's floor agrees and the holder says
/// on — this engine itself when it holds the lease, else the holder's frame on its own
/// authenticated control connection (`None`: no holder, no connection or no frame yet).
#[cfg(any(not(target_os = "ios"), test))]
pub(crate) fn docs_homes_on(
    floor_ok: bool,
    holder_is_me: bool,
    holder_frame: Option<bool>,
) -> bool {
    floor_ok && (holder_is_me || holder_frame == Some(true))
}

/// This engine holds the hub lease (67 §4.4). `true` until the mesh actor
/// says otherwise, so a single engine without the mesh plugin does every hub
/// duty. Set on every [`MeshEvent::Lease`]; read by plugins whose work is a
/// hub duty (schedule ticks).
static HUB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// The lease as the mesh actor last saw it: `None` before its first [`MeshEvent::Lease`]
/// (no mesh plugin, or not started yet), then `Some(this engine holds it)`. Subsystems whose
/// work is a hub duty (dreaming, channel listeners) start and stop on its changes.
static HUB_WATCH: std::sync::LazyLock<tokio::sync::watch::Sender<Option<bool>>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::Sender::new(None));

/// The mesh actor calls this on every lease change.
pub fn set_hub(hub: bool) {
    HUB.store(hub, std::sync::atomic::Ordering::Relaxed);
    HUB_WATCH.send_replace(Some(hub));
}

/// Follow the lease: `None` until the mesh actor emitted one, then whether this engine is
/// the hub ([`set_hub`]).
pub fn hub_watch() -> tokio::sync::watch::Receiver<Option<bool>> {
    HUB_WATCH.subscribe()
}

/// Is this engine the hub? `true` when no mesh is running.
pub fn is_hub() -> bool {
    HUB.load(std::sync::atomic::Ordering::Relaxed)
}

/// 182 M2a: the first sync with the mesh is done (or there is nothing to sync
/// with). `true` without a mesh or without paired peers; an engine with peers
/// starts `false` until every connected peer's first replica exchange landed.
static SYNCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Wakes [`wait_synced`] when [`set_synced`] sets the flag.
static SYNCED_NOTIFY: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// The mesh plugin flips this at start and once the first sync is done.
pub fn set_synced(done: bool) {
    SYNCED.store(done, std::sync::atomic::Ordering::Relaxed);
    if done {
        SYNCED_NOTIFY.notify_waiters();
    }
}

/// Task work (dispatch, sweeps, owner writes, desk-turn resumes) may run on this
/// engine's rows: the first sync is done (182 M2a).
pub fn synced() -> bool {
    SYNCED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Returns once [`synced`] holds (at once when it already does).
// TODO(210-M2): the settle rule of 210 §5.7 (`mesh/share_key` and `share/*` rows) waits on it.
pub async fn wait_synced() {
    loop {
        let notified = SYNCED_NOTIFY.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if synced() {
            return;
        }
        notified.await;
    }
}

/// 182 M1: re-announce `table`'s rows matching `filter` (one `?`, bound to
/// `""`) — only `columns` when given — when a peer connects, at most once per
/// peer a minute (a flapping link). A peer that attached a column after our
/// writes went by recorded them unapplied; this sends them again under their
/// own clocks (LWW-safe, a no-op elsewhere).
/// ponytail: the whole matching set per connect; a per-peer digest if tables grow large.
pub fn reannounce_on_connect(
    rt: &Runtime,
    handle: replica::ReplicaHandle,
    table: &'static str,
    filter: &'static str,
    columns: Option<&'static [&'static str]>,
) {
    reannounce_on_connect_with(rt, handle, table, filter, String::new(), columns);
}

/// [`reannounce_on_connect`] with `filter`'s `?` bound to `arg`.
fn reannounce_on_connect_with(
    rt: &Runtime,
    handle: replica::ReplicaHandle,
    table: &'static str,
    filter: &'static str,
    arg: String,
    columns: Option<&'static [&'static str]>,
) {
    let rt = rt.clone();
    tokio::spawn(async move {
        let Some(mesh) = rt.lookup_when::<Mesh>(MESH_ACTOR).await else {
            return;
        };
        let Ok(mut events) = mesh.ask(Subscribe).await else {
            return;
        };
        let mut last: HashMap<String, tokio::time::Instant> = HashMap::new();
        loop {
            match events.recv().await {
                Ok(MeshEvent::Peer(replica::PeerEvent::Connected(p))) => {
                    let now = tokio::time::Instant::now();
                    if last
                        .get(&p.0)
                        .is_some_and(|t| now - *t < Duration::from_secs(60))
                    {
                        continue;
                    }
                    last.insert(p.0, now);
                    match handle.reannounce(table, filter, &arg, columns).await {
                        Ok(n) => tracing::debug!(table, n, "182: rows re-announced on connect"),
                        Err(e) => tracing::warn!(table, "182: re-announce: {e:#}"),
                    }
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
}

/// This engine's display name once the plugin read `mesh.name` (67 §8); empty
/// until then. Read by plugins naming the local engine in text (`agent:
/// "<harness>@<engine>"`, `tasks::place`) without a round trip to the actor.
static SELF_NAME: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());

/// The mesh plugin sets this at start (and a test may, to name the engine).
pub fn set_self_name(name: &str) {
    *SELF_NAME.write().unwrap_or_else(|p| p.into_inner()) = name.to_owned();
}

/// This engine's name as its peers see it: `mesh.name`, else the hostname.
pub fn self_name() -> String {
    let n = SELF_NAME.read().unwrap_or_else(|p| p.into_inner());
    if n.is_empty() {
        platform::process::hostname().to_owned()
    } else {
        n.clone()
    }
}

/// This engine's mesh id once the plugin read its identity (182: the
/// `engine:` key a new schedule is stamped with); `None` before or without a mesh.
static SELF_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The mesh plugin sets this at start.
pub fn set_self_id(id: &str) {
    let _ = SELF_ID.set(id.to_owned());
}

/// This engine's mesh id; `None` before the mesh plugin started or without one.
pub fn self_id() -> Option<String> {
    SELF_ID.get().cloned()
}

/// XTICK: this engine's mesh id from `data_dir`'s identity file — readable
/// before the mesh plugin starts; `None` without one (never creates it).
pub fn stored_self_id(data_dir: &std::path::Path) -> Option<String> {
    let dir = data_dir.join(DIR);
    identity::load_ed25519_id(&dir).map(|i| i.0)
}

/// The bound endpoint, for [`is_paired`]; set once at plugin start.
#[cfg(not(target_os = "ios"))]
static NET: std::sync::OnceLock<Arc<Net>> = std::sync::OnceLock::new();

/// 183 §7.2: the bound endpoint, for the a2a plugin's `theuth/a2a/1` reach; `None` before the
/// mesh plugin bound it (or without a mesh).
pub fn net() -> Option<Arc<Net>> {
    #[cfg(not(target_os = "ios"))]
    {
        NET.get().cloned()
    }
    #[cfg(target_os = "ios")]
    {
        None
    }
}

/// 182 S3/S8: `id` (a mesh engine id) is a paired peer of this engine;
/// `None` (unknown) before the mesh plugin bound its endpoint.
pub fn is_paired(id: &str) -> Option<bool> {
    #[cfg(not(target_os = "ios"))]
    {
        NET.get()
            .map(|n| n.paired_ids().iter().any(|p| p.to_string() == id))
    }
    #[cfg(target_os = "ios")]
    {
        let _ = id;
        Some(false)
    }
}

/// XTICK: this engine has a paired peer; `None` (unknown) before the mesh
/// plugin bound its endpoint.
pub fn has_peers() -> Option<bool> {
    #[cfg(not(target_os = "ios"))]
    {
        NET.get().map(|n| !n.paired_ids().is_empty())
    }
    #[cfg(target_os = "ios")]
    {
        Some(false)
    }
}

/// 183 R1 (S8): the mesh engines connected right now (ids as text); `None`
/// before the mesh plugin bound its endpoint (or without a mesh).
pub fn connected_ids() -> Option<Vec<String>> {
    #[cfg(not(target_os = "ios"))]
    {
        NET.get()
            .map(|n| n.connected().into_iter().map(|(id, _)| id.0).collect())
    }
    #[cfg(target_os = "ios")]
    {
        Some(Vec::new())
    }
}

/// 183 §6.1: how many machines this engine is paired with; `None` before the mesh plugin bound
/// its endpoint (or without a mesh). The agent's absent-`agent.communication` default reads it.
pub fn paired_count() -> Option<usize> {
    #[cfg(not(target_os = "ios"))]
    {
        NET.get().map(|n| n.paired_ids().len())
    }
    #[cfg(target_os = "ios")]
    {
        Some(0)
    }
}

/// 183 §6.3: when this engine last heard from `id` (ms since epoch), from the connection
/// bookkeeping peer events keep, without asking the actor; `None` when never seen this run.
pub fn last_seen_ms(id: &str) -> Option<u64> {
    #[cfg(not(target_os = "ios"))]
    {
        NET.get()?.last_seen(id)
    }
    #[cfg(target_os = "ios")]
    {
        let _ = id;
        None
    }
}

/// 183 §6.2 (W-14): `mesh.messaging_off`, kept current by the plugin and [`SetMessaging`].
static MESSAGING_OFF: std::sync::RwLock<Vec<String>> = std::sync::RwLock::new(Vec::new());

/// Replace the per-machine deny list (the plugin at start, [`SetMessaging`], tests).
pub fn set_messaging_off(ids: Vec<String>) {
    *MESSAGING_OFF.write().unwrap_or_else(|p| p.into_inner()) = ids;
}

/// 183 §6.2: agent messages between this engine and `id` are off here (`mesh.messaging_off`).
pub fn messaging_off(id: &str) -> bool {
    MESSAGING_OFF
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .any(|x| x == id)
}

/// `data_dir`'s mesh store opened read-only (before the mesh plugin starts);
/// `None` without one.
#[cfg(not(target_os = "ios"))]
async fn stored_pool(data_dir: &std::path::Path) -> Option<sqlx::SqlitePool> {
    let path = data_dir.join(DB);
    if !path.exists() {
        return None;
    }
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&path)
        .read_only(true);
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .ok()
}

/// 182 M2a/S11: `data_dir`'s mesh store lists a paired peer — readable before
/// the mesh plugin starts (read-only; `false` without a store).
pub async fn has_stored_peers(data_dir: &std::path::Path) -> bool {
    #[cfg(not(target_os = "ios"))]
    {
        let Some(pool) = stored_pool(data_dir).await else {
            return false;
        };
        let n: Result<(i64,), _> = sqlx::query_as("SELECT COUNT(*) FROM peers")
            .fetch_one(&pool)
            .await;
        pool.close().await;
        n.is_ok_and(|(n,)| n > 0)
    }
    #[cfg(target_os = "ios")]
    {
        let _ = data_dir;
        false
    }
}

/// XTICK: [`has_peers`] before the mesh plugin starts — the stored paired set
/// as [`store::Store::peers`] reads it (183 R4): not this engine, not
/// tombstoned, not quarantined. A store from before 183 (no `peer_origin`
/// yet) has no quarantine to leave out.
pub async fn has_stored_paired(data_dir: &std::path::Path) -> bool {
    #[cfg(not(target_os = "ios"))]
    {
        let Some(pool) = stored_pool(data_dir).await else {
            return false;
        };
        let me = stored_self_id(data_dir).unwrap_or_default();
        let mut n: Result<(i64,), _> = sqlx::query_as(
            "SELECT COUNT(*) FROM peers p WHERE p.id != ?1 AND p.removed_ms IS NULL \
             AND NOT EXISTS (SELECT 1 FROM peer_origin o \
                 WHERE o.id = p.id AND o.quarantined AND NOT o.confirmed)",
        )
        .bind(&me)
        .fetch_one(&pool)
        .await;
        if n.is_err() {
            n = sqlx::query_as(
                "SELECT COUNT(*) FROM peers p WHERE p.id != ?1 AND p.removed_ms IS NULL",
            )
            .bind(&me)
            .fetch_one(&pool)
            .await;
        }
        pool.close().await;
        n.is_ok_and(|(n,)| n > 0)
    }
    #[cfg(target_os = "ios")]
    {
        let _ = data_dir;
        false
    }
}

/// `ask` → `Result<MeshStatus, String>`: this engine, its peers, the lease.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Status;

/// `ask` → `Result<MeshLease, String>`: this engine's identity and current hub lease from
/// in-memory state (no SQLite, no stats, no replica or docs-gate round trips).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Lease;

/// `ask` → `Result<MeshPeers, String>`: this engine's identity, paired peers, and hub lease
/// (skips `engine_stats`, `availability_30d`, `replica::stats`, `quarantined`, and `docs_gate`).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Peers;

/// `ask` → `Result<Peer, String>`: pair with the engine behind `pairing`
/// (`t mesh add <string>`, 67 §4.1). Mutual and transitive: both sides learn
/// each other's peer set.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddPeer(pub String);

/// `ask` → `Result<(), String>`: leave an engine out of the mesh (`t mesh remove`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemovePeer(pub EngineId);

/// 183 R1 (D11, S6): `ask` → `Result<(), String>`: [`RemovePeer`], with the rotation's record
/// carrying `device_reset_pending` (written with the mint, so a crash before the device-key
/// reset retries it) when `reset_devices` (`mesh_remove(id, true)`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Unpair {
    /// The engine to leave out.
    pub id: EngineId,
    /// Also reset phone and iPad pairing.
    pub reset_devices: bool,
}

/// 183 R1 (S1): `ask` → `Result<(), String>`: keep (`true`) or drop a quarantined machine
/// (`mesh_confirm_peer`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfirmPeer {
    /// The quarantined engine.
    pub id: EngineId,
    /// Pair it again.
    pub keep: bool,
}

/// `ask` → `Result<LeaseState, String>`: change this engine's lease preference; written
/// to `mesh.hub` in config and advertised.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SetHubPref(pub HubPref);

/// `ask` → `Result<String, String>`: set the mesh's display name (`mesh_meta["name"]`,
/// replicated mesh-wide); returns the trimmed stored name.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetMeshName(pub String);

/// `ask` → `Result<EngineClass, String>`: pin this engine's machine class (`Some`), or
/// clear the override back to auto-detection (`None`); written to `mesh.class` in config.
/// Returns the effective class.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SetClass(pub Option<EngineClass>);

/// `ask` → `Result<LeaseState, String>`: force `EngineId` (self or reachable peer) to hold
/// the hub lease immediately by writing replicated `mesh_meta["hub_force"]`, gossiping
/// `ForceHub`, and re-running election.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForceHub(pub EngineId);

/// `ask` → `Result<Option<runtime::PauseAll>, String>`: read the replicated
/// `mesh_meta["pause_all"]` state (`None` until any engine writes it).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct GetPauseAll;

/// `ask` → `Result<runtime::PauseAll, String>`: write `mesh_meta["pause_all"]`
/// (replicated LWW by HLC) and flush the replica outbox immediately.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetPauseAll(pub runtime::PauseAll);

/// `ask` → `Result<String, String>`: a pairing string another engine can
/// `t mesh add` (`t mesh pair`).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct PairingString;

/// 224: `ask` → `Result<String, String>`: a key-less, single-use pairing ticket that lives
/// `ttl_ms` (capped at an hour), for a cloud node. Separate from the Settings pairing string
/// and opens no Nearby window.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct RemoteTicket {
    /// How long the ticket works (ms).
    pub ttl_ms: u64,
}

/// `ask` → `Result<Vec<EngineStats>, String>`: what every known engine
/// advertises (this one included), for placement (`mesh_peers`, 67 §8).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct ListStats;

/// `ask` → `broadcast::Receiver<MeshEvent>`: live peer and lease events.
#[derive(Clone, Copy, Debug, Default)]
pub struct Subscribe;

/// 183 §10.1: `ask` → `Result<Vec<NearbyEngine>, String>`: engines the Nearby browse sees,
/// not paired (`mesh_nearby`); empty while no window is open.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Nearby;

/// 183 §10.1: `ask` → `Result<(), String>`: open (`true`, a 30 s lease the caller renews) or
/// close the Nearby window: advertise + browse `_theuth-mesh._udp` (`mesh_nearby_watch`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct NearbyWatch(pub bool);

/// 183 §10.1: `ask` → `Result<PairCeremony, String>`: start a code-checked pairing with a
/// Nearby engine (`mesh_pair_nearby`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairNearby(pub EngineId);

/// 183 §10.1: `ask` → `Result<(), String>`: this side's Pair (`accept`) or Cancel for a
/// ceremony (`mesh_pair_answer`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PairAnswer {
    /// [`PairCeremony::id`].
    pub ceremony: uuid::Uuid,
    /// Pair (`true`) or Cancel.
    pub accept: bool,
}

/// 183 §6.2 (W-14): `ask` → `Result<(), String>`: let agents on this engine and `id`
/// message each other (`on`), or not; writes `mesh.messaging_off` (`mesh_set_messaging`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetMessaging {
    /// The other engine.
    pub id: EngineId,
    /// Agents can message.
    pub on: bool,
}

/// 183 §6.7: `ask` → `Result<(), String>`: the "Let nearby machines find this one while
/// pairing" switch; writes `mesh.nearby` (`mesh_set_nearby`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SetNearby(pub bool);

/// 183 §6.7: `ask` → `Result<(), String>`: rename a machine (`mesh_rename`): `mesh.name` for
/// this engine, the replicated `peers.name` otherwise.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rename {
    /// The machine.
    pub id: EngineId,
    /// Its new display name.
    pub name: String,
}

/// 183 §12.9: `ask` → `Result<UnpairPreview, String>`: what unpairing `id` means
/// (`mesh_unpair_preview`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreviewUnpair(pub EngineId);

/// 183 §6.9.12: `ask` → `Result<secrets::RotationState, String>`: rotate the vault key
/// without an unpair, or retry a failed rotation (`vault_rotate`).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct RotateVault;

/// 184 §8.1: `ask` → [`DocsGateState`]: this engine's docs floor and `homes_on`. The document
/// actor asks on every `MeshEvent` and every 30 s.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct DocsGate;

/// 184 §4.9: `ask` → `Vec<EngineId>`: the ids of tombstoned (unpaired) rows in the peer table;
/// quarantined rows are not removed. The holder re-homes documents homed on them.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct RemovedPeers;

/// 240 §3.7: `ask` → `()`: install or replace the `theuth/window/1` (`ALPN_WINDOW`)
/// connection handler on the mesh router.
#[cfg(not(target_os = "ios"))]
pub struct SetWindowHandler(pub Arc<dyn WindowAlpn>);

/// 240 §3.7: `ask` → `Result<iroh::endpoint::Connection, String>`: dial a dedicated
/// uncached `theuth/window/1` (`ALPN_WINDOW`) QUIC connection to a paired peer.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
pub struct DialWindow(pub PeerId);

/// What rides on the gossip topic (67 §4.3, §4.6). A heartbeat only confirms
/// liveness: everything the election needs is the replicated `engine_stats`
/// row, and `stats_hlc` names the version of that row the sender has written.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug, Serialize, Deserialize)]
enum GossipMsg {
    Heartbeat {
        id: EngineId,
        is_hub: bool,
        stats_hlc: String,
    },
    LeaseRelease {
        id: EngineId,
    },
    ForceHub {
        target: EngineId,
        at_ms: u64,
    },
}

/// What this engine last heard from a peer.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
struct Seen {
    last_hb_ms: u64,
    stats_hlc: String,
    /// 182 D5: its last heartbeat said it holds the lease.
    is_hub: bool,
}

#[cfg(not(target_os = "ios"))]
struct Live {
    lease: LeaseState,
    seen: HashMap<EngineId, Seen>,
    self_stats: EngineStats,
    /// `hlc` of our last `engine_stats` write (what heartbeats carry).
    stats_hlc: String,
    /// When each connected peer's open `availability` interval last hit its row.
    touches: store::Touches,
}

/// Shared by the actor and its background loops.
#[cfg(not(target_os = "ios"))]
struct Ctx {
    rt: Runtime,
    cfg: Mutex<MeshConfig>,
    config_path: PathBuf,
    store: store::Store,
    net: Arc<Net>,
    events: broadcast::Sender<MeshEvent>,
    gossip_tx: broadcast::Sender<GossipMsg>,
    replica_handle: std::sync::OnceLock<replica::ReplicaHandle>,
    first_seen_ms: u64,
    started_ms: u64,
    live: Mutex<Live>,
}

#[cfg(not(target_os = "ios"))]
impl Ctx {
    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn cfg(&self) -> MeshConfig {
        Self::lock(&self.cfg).clone()
    }

    /// Set `mesh.<key>: <value>` (a YAML scalar or flow value) in the config file.
    fn write_config(&self, key: &str, value: &str) -> Result<(), String> {
        runtime::write_config_value(&self.config_path, "mesh", key, value)
            .map_err(|e| format!("write {}: {e}", self.config_path.display()))
    }

    /// Capture pending replicated writes immediately when replica is attached.
    async fn flush_replica(&self) {
        if let Some(h) = self.replica_handle.get()
            && let Err(e) = h.flush().await
        {
            tracing::debug!("mesh: replica flush: {e:#}");
        }
    }

    /// Reconcile replicated `mesh_meta["pause_all"]` with the local persisted gate at startup.
    ///
    /// Called by both `MeshPlugin::start` and `start_pause_all_test_node` so startup reconcile
    /// is tested directly through production code.
    async fn reconcile_pause_all(&self) {
        match self.store.pause_all_get().await {
            Ok(Some(state)) => {
                if state != self.rt.pause_all_state() {
                    let _ = self.rt.pause_all_gate().set(state);
                    self.emit(MeshEvent::Changed {
                        reason: "pause_all".into(),
                    })
                    .await;
                }
            }
            Ok(None) if self.rt.is_paused_all() => {
                let local = self.rt.pause_all_state();
                if let Err(e) = self.store.pause_all_set(&local).await {
                    tracing::warn!("mesh: seed pause_all from local gate: {e:#}");
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("mesh: pause_all_get at startup: {e:#}"),
        }
    }

    /// Spawn the production replica watcher that consumes incoming `replica::ChangeBatch`es,
    /// invalidates availability cache, updates `PauseAllGate` on replicated `mesh_meta["pause_all"]`,
    /// recomputes leases, and emits `MeshEvent::Changed`.
    fn spawn_replica_watcher(
        self: Arc<Self>,
        handle: &replica::ReplicaHandle,
        mut feed: broadcast::Receiver<replica::ChangeBatch>,
    ) {
        let own_origin = handle.origin().clone();
        let stop = self.rt.shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = stop.cancelled() => break,
                    ev = feed.recv() => match ev {
                        Ok(batch) => {
                            if batch.origin == own_origin {
                                continue;
                            }
                            invalidate_replicated_availability(&self.store, &batch.changes);
                            let (need_recompute, reason) =
                                replica_change_effect(&batch.changes);
                            let pause_all_changed = batch.changes.iter().any(|ch| {
                                ch.table == "mesh_meta" && ch.pk == "pause_all"
                            });
                            if pause_all_changed
                                && let Ok(Some(state)) =
                                    self.store.pause_all_get().await
                            {
                                let _ = self.rt.pause_all_gate().set(state);
                                if reason != Some("pause_all") {
                                    self.emit(MeshEvent::Changed {
                                        reason: "pause_all".into(),
                                    })
                                    .await;
                                }
                            }
                            if need_recompute {
                                self.recompute("replica").await;
                            }
                            if let Some(reason) = reason {
                                self.emit(MeshEvent::Changed {
                                    reason: reason.into(),
                                })
                                .await;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            self.store.invalidate_availability_cache();
                            if let Ok(Some(state)) =
                                self.store.pause_all_get().await
                                && state != self.rt.pause_all_state()
                            {
                                let _ = self.rt.pause_all_gate().set(state);
                                self.emit(MeshEvent::Changed {
                                    reason: "pause_all".into(),
                                })
                                .await;
                            }
                            self.recompute("replica").await;
                            self.emit(MeshEvent::Changed {
                                reason: "replica".into(),
                            })
                            .await;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        });
    }

    fn lease(&self) -> LeaseState {
        Self::lock(&self.live).lease.clone()
    }

    async fn peers_snapshot(&self) -> Result<MeshPeers, String> {
        let peers = self.store.peers().await.map_err(|e| e.to_string())?;
        let peers = peers.iter().map(|p| self.net.peer_of(p)).collect();
        Ok(MeshPeers {
            self_id: self.net.id.clone(),
            self_name: self.net.name(),
            peers,
            lease: self.lease(),
        })
    }

    fn is_hub(&self) -> bool {
        Self::lock(&self.live).lease.holder.as_ref() == Some(&self.net.id)
    }

    async fn status(&self) -> Result<MeshStatus, String> {
        let peers = self.store.peers().await.map_err(|e| e.to_string())?;
        let mesh_name = self
            .store
            .meta_get("name")
            .await
            .map_err(|e| e.to_string())?;
        // 183 §9.2: the replicated `engine_stats` rows.
        let stats = self.store.stats().await.map_err(|e| e.to_string())?;
        let hub_by_id: HashMap<&EngineId, HubPref> =
            stats.iter().map(|s| (&s.id, s.hub_pref)).collect();
        let version_by_id: HashMap<&EngineId, &str> = stats
            .iter()
            .filter_map(|s| {
                s.version
                    .as_deref()
                    .filter(|v| !v.is_empty())
                    .map(|v| (&s.id, v))
            })
            .collect();
        let peers = peers
            .iter()
            .map(|p| {
                let mut peer = self.net.peer_of(p);
                // Hydrate `hub_pref` and `version` from replicated `engine_stats`
                // so a peer's hub preference and running version are never stale.
                if let Some(&pref) = hub_by_id.get(&peer.id) {
                    peer.hub_pref = pref;
                }
                if let Some(&ver) = version_by_id.get(&peer.id) {
                    peer.version = Some(ver.to_owned());
                }
                peer
            })
            .collect();
        let cfg = self.cfg();
        Ok(MeshStatus {
            self_id: self.net.id.clone(),
            self_name: self.net.name(),
            mesh_name,
            peers,
            lease: self.lease(),
            traffic: self.net.traffic(),
            replica: replica::stats().await,
            stats,
            relay: self.net.relay_state(),
            messaging_off: cfg.messaging_off.into_iter().map(EngineId).collect(),
            nearby: cfg.nearby,
            quarantined: self.net.quarantined().await.map_err(|e| e.to_string())?,
            docs_homes_on: self.docs_gate().await.homes_on,
            self_hub_pref: cfg.hub,
            self_class_override: cfg.class,
        })
    }

    /// 184 §8.1: the docs gate under the current lease ([`Net::docs_gate`]).
    async fn docs_gate(&self) -> DocsGateState {
        self.net
            .docs_gate(self.lease().holder.as_ref(), now_ms())
            .await
    }

    async fn emit(&self, ev: MeshEvent) {
        if let MeshEvent::Lease(l) = &ev {
            // Hub duties (67 §4.4): OAuth refresh, schedule ticks.
            let hub = l.holder.as_ref() == Some(&self.net.id);
            oauth::set_hub(hub);
            set_hub(hub);
            // 184 §8.1: the holder decides the docs gate.
            self.net.docs.changed.notify_one();
        }
        let _ = self.events.send(ev.clone());
        self.rt.publish(ev).await;
    }

    /// Probe and store this engine's stats. Unchanged stats are not
    /// rewritten: every write is a replicated batch, and heartbeats already
    /// carry liveness.
    async fn refresh_stats(&self) {
        let cfg = self.cfg();
        let hub = cfg.hub;
        let (id, started, data_dir) = (
            self.net.id.clone(),
            self.started_ms,
            self.rt.data_dir.clone(),
        );
        let Ok(mut s) = tokio::task::spawn_blocking(move || {
            stats::probe(id, started, &data_dir, &cfg.workspaces, cfg.class)
        })
        .await
        else {
            return;
        };
        s.hub_pref = hub;
        if Self::lock(&self.live).self_stats == s {
            return;
        }
        self.write_stats(s).await;
    }

    /// Write `s` as our `engine_stats` row (current `hub_pref`), remember it.
    async fn write_stats(&self, mut s: EngineStats) {
        let hub_pref = self.cfg().hub;
        s.hub_pref = hub_pref;
        match self
            .store
            .put_stats(&s, hub_pref, self.first_seen_ms, now_ms())
            .await
        {
            Ok(hlc) => {
                let mut live = Self::lock(&self.live);
                live.self_stats = s;
                live.stats_hlc = hlc;
            }
            Err(e) => tracing::warn!("mesh: engine_stats: {e:#}"),
        }
        self.flush_replica().await;
    }

    /// Election over the connected, heartbeating set (67 §4.3–§4.5). A peer
    /// whose `engine_stats` row has not replicated yet is not a candidate:
    /// nothing is requested, the change feed delivers it. Emits
    /// `MeshEvent::Lease` and appends to `lease_log` on change.
    async fn recompute(&self, hint: &str) {
        let now = now_ms();
        let cfg = self.cfg();
        let lapse_ms = cfg.lapse_secs * 1000;
        let mut cands = Vec::new();
        let (incumbent, incumbent_since_ms, self_stats, seen) = {
            let live = Self::lock(&self.live);
            (
                live.lease.holder.clone(),
                live.lease.since_ms,
                live.self_stats.clone(),
                live.seen.clone(),
            )
        };
        cands.push(Candidate {
            id: self.net.id.clone(),
            hub_pref: cfg.hub,
            availability_30d: self
                .store
                .availability_30d(&self.net.id, now)
                .await
                .unwrap_or(1.0),
            class: self_stats.class,
            uptime_since_ms: self.started_ms,
            first_seen_ms: self.first_seen_ms,
            connected_since_ms: self.started_ms,
        });
        // A connected peer is a candidate: the QUIC control connection is the liveness signal
        // (a dead peer drops out through `Disconnected`). Heartbeat age used to gate this, but
        // iroh-gossip delivery between two peers proved to pause for 30–60 s at a time (69 smoke),
        // which split the lease — two hubs, the mesh id flapping at the relay every few seconds.
        // A heartbeat still carries `is_hub`/`stats_hlc`; its absence is logged, not acted on.
        let mut claimers = Vec::new();
        for (id, since_ms) in self.net.connected() {
            if let Some(s) = seen.get(&id) {
                if now.saturating_sub(s.last_hb_ms) > lapse_ms {
                    tracing::debug!(
                        "mesh: no heartbeat from {id} for {} s while connected (last stats {}); gossip lagging",
                        (now - s.last_hb_ms) / 1000,
                        s.stats_hlc
                    );
                }
                if s.is_hub {
                    claimers.push(id.clone());
                }
            }
            match self.store.candidate(&id, since_ms, now).await {
                Ok(Some(c)) => cands.push(c),
                Ok(None) => tracing::debug!("mesh: no engine_stats row for {id} yet; waiting"),
                Err(e) => tracing::warn!("mesh: engine_stats for {id}: {e:#}"),
            }
        }
        let force = self.store.hub_force_get().await.ok().flatten();
        let forced_target = lease::active_force(
            &cands,
            incumbent.as_ref(),
            incumbent_since_ms,
            now,
            force.as_ref(),
        )
        .map(|c| c.id.clone());
        let dual = incumbent.as_ref() == Some(&self.net.id) && !claimers.is_empty();
        // 182 S9: for its first `lapse` + 30 s a (re)started engine does not take
        // the lease from a connected holder that has been up longer — it follows
        // it; rank decides later, under the handover grace (no churn on restart).
        // A `Prefer` engine follows only a `Prefer` elder. An active `hub_force`
        // bypasses the restart-elder hold.
        let elder = (forced_target.is_none()
            && now.saturating_sub(self.started_ms) < lapse_ms + RESTART_HOLD_MS)
            .then(|| lease::restart_elder(&cands, &claimers, cfg.hub, self.started_ms))
            .flatten();
        let holder = match elder {
            Some(h) => Some(h),
            None => lease::resolve(
                &cands,
                incumbent.as_ref(),
                incumbent_since_ms,
                &self.net.id,
                &claimers,
                now,
                cfg.probation_secs * 1000,
                cfg.handover_secs * 1000,
                force.as_ref(),
            ),
        };
        if holder == incumbent {
            return;
        }
        let is_forced = forced_target.is_some() && holder == forced_target;
        let reason = match (&holder, &incumbent) {
            (None, _) => "none",
            _ if is_forced => "force",
            // 182 D5: two holders met; the loser releases at once.
            _ if dual => "two holders",
            (Some(h), _)
                if cands
                    .iter()
                    .any(|c| &c.id == h && c.hub_pref == HubPref::Prefer) =>
            {
                "prefer"
            }
            (Some(_), None) => "elected",
            (Some(_), Some(inc)) if cands.iter().any(|c| &c.id == inc) => "handover",
            (Some(_), Some(_)) => hint,
        };
        let since_ms = if is_forced {
            now.max(force.as_ref().map_or(now, |f| f.at_ms))
        } else {
            now
        };
        let lease = LeaseState {
            holder: holder.clone(),
            since_ms,
            reason: reason.to_owned(),
        };
        Self::lock(&self.live).lease = lease.clone();
        tracing::info!(
            "mesh: lease → {:?} ({reason})",
            holder.as_ref().map(|h| &h.0[..8.min(h.0.len())])
        );
        if let Err(e) = self
            .store
            .lease_log(since_ms, holder.as_ref(), reason)
            .await
        {
            tracing::warn!("mesh: lease_log: {e:#}");
        }
        self.emit(MeshEvent::Lease(lease)).await;
    }

    /// Record a heartbeat. The stats themselves arrive by replication.
    fn on_heartbeat(&self, hb: GossipMsg) {
        let GossipMsg::Heartbeat {
            id,
            stats_hlc,
            is_hub,
        } = hb
        else {
            return;
        };
        if id == self.net.id {
            return;
        }
        Self::lock(&self.live).seen.insert(
            id,
            Seen {
                last_hb_ms: now_ms(),
                stats_hlc,
                is_hub,
            },
        );
    }

    /// Everything that keeps the lease honest: heartbeats out and in,
    /// availability intervals, re-election on every change, release on stop.
    async fn run_lease(self: Arc<Self>, cancel: CancellationToken) {
        let topic = TopicId::from_bytes(sha2::Sha256::digest(b"theuth/mesh/lease/1").into());
        let Ok(topic) = self
            .net
            .gossip
            .subscribe(topic, self.net.paired_ids())
            .await
        else {
            tracing::warn!("mesh: gossip subscribe failed; lease disabled");
            return;
        };
        let (sender, mut receiver) = topic.split();
        let mut gossip_out = self.gossip_tx.subscribe();
        let mut peer_events = self.net.subscribe_peers();
        let mut peers_gen = self.net.peers_gen.subscribe();
        let mut tick = tokio::time::interval(Duration::from_secs(self.cfg().heartbeat_secs.max(1)));
        let mut known = self.net.paired_ids();
        // Every peer starts an "unreachable" interval; connects flip it.
        if let Ok(peers) = self.store.peers().await {
            for p in &peers {
                let _ = self
                    .store
                    .availability_open(&self.net.id, &p.id, false, now_ms())
                    .await;
            }
        }
        // An engine with stored peers does not elect itself at start: it says "no holder" (every
        // follower stops serving) until a peer's first heartbeat arrives or `lapse_secs` pass. Before (69 smoke) a
        // restarted engine elected itself over the candidate set {self} in 0.3 s, registered the
        // mesh id at the relay and bounced every device five times before the incumbent's view
        // reached it; a lone engine (no peers) still elects itself at once.
        let mut warming = !known.is_empty();
        let warm_deadline =
            tokio::time::Instant::now() + Duration::from_secs(self.cfg().lapse_secs.max(1));
        if warming {
            let lease = LeaseState {
                holder: None,
                since_ms: now_ms(),
                reason: "start".into(),
            };
            Self::lock(&self.live).lease = lease.clone();
            tracing::info!(
                "mesh: lease → None (start: {} stored peer(s), waiting for one to connect)",
                known.len()
            );
            self.emit(MeshEvent::Lease(lease)).await;
        } else {
            self.recompute("start").await;
        }
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep_until(warm_deadline), if warming => {
                    warming = false;
                    self.recompute("start").await;
                }
                msg = gossip_out.recv() => match msg {
                    Ok(m) => {
                        if let Ok(bytes) = serde_json::to_vec(&m) {
                            let _ = sender.broadcast(bytes.into()).await;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {}
                },
                _ = tick.tick() => {
                    let now = now_ms();
                    let connected = self.net.connected();
                    // Idle-writer guard (69 audit): the row is written on open,
                    // close and every `availability_flush_secs`, not per heartbeat.
                    let due: Vec<EngineId> = {
                        let mut live = Self::lock(&self.live);
                        connected.iter().filter(|(id, _)| live.touches.due(id, now)).map(|(id, _)| id.clone()).collect()
                    };
                    for id in &due {
                        let _ = self.store.availability_touch(&self.net.id, id, now).await;
                    }
                    let (is_hub, stats_hlc) = {
                        let live = Self::lock(&self.live);
                        (live.lease.holder.as_ref() == Some(&self.net.id), live.stats_hlc.clone())
                    };
                    let hb = GossipMsg::Heartbeat { id: self.net.id.clone(), is_hub, stats_hlc };
                    if let Ok(bytes) = serde_json::to_vec(&hb) {
                        let _ = sender.broadcast(bytes.into()).await;
                    }
                    if !warming { self.recompute("lapse").await; }
                }
                ev = receiver.next() => match ev {
                    Some(Ok(GossipEvent::Received(msg))) => match serde_json::from_slice::<GossipMsg>(&msg.content) {
                        // P2-F1: the neighbour that delivered it and the engine it names must both
                        // be paired (a removed engine's frames, and its own id, count for nothing).
                        Ok(GossipMsg::Heartbeat { id, .. } | GossipMsg::LeaseRelease { id })
                            if !self.net.gossip_admits(&msg.delivered_from, &id) =>
                        {
                            tracing::debug!("mesh: gossip about {id} via {} dropped: not paired", msg.delivered_from.fmt_short());
                        }
                        Ok(GossipMsg::ForceHub { target, .. })
                            if !self.net.is_paired(&msg.delivered_from)
                                || (target != self.net.id
                                    && !self.net.gossip_admits(&msg.delivered_from, &target)) =>
                        {
                            tracing::debug!("mesh: gossip ForceHub({target}) via {} dropped: not paired", msg.delivered_from.fmt_short());
                        }
                        Ok(hb @ GossipMsg::Heartbeat { .. }) => {
                            self.on_heartbeat(hb);
                            // 182 D5: a starting engine elects on the first heartbeat (not the
                            // connect): a holder's `is_hub` makes it the incumbent, so the
                            // handover grace keeps it instead of two holders meeting.
                            warming = false;
                            self.recompute("heartbeat").await;
                        }
                        Ok(GossipMsg::LeaseRelease { id }) => {
                            Self::lock(&self.live).seen.remove(&id);
                            self.recompute("release").await;
                        }
                        Ok(GossipMsg::ForceHub { target, at_ms }) => {
                            let existing = self.store.hub_force_get().await.ok().flatten();
                            if existing.is_none_or(|e| at_ms > e.at_ms)
                                && let Err(e) = self.store.hub_force_set(&target, at_ms).await
                            {
                                tracing::warn!("mesh: hub_force_set: {e:#}");
                            }
                            warming = false;
                            self.recompute("force").await;
                            self.emit(MeshEvent::Changed { reason: "hub_force".into() }).await;
                        }
                        Err(e) => tracing::debug!("mesh: gossip payload: {e}"),
                    },
                    Some(Ok(other)) => tracing::debug!("mesh: gossip {other:?}"),
                    Some(Err(e)) => tracing::debug!("mesh: gossip: {e}"),
                    None => break,
                },
                ev = peer_events.recv() => match ev {
                    Ok(ev) => {
                        let (p, up) = match &ev {
                            PeerEvent::Connected(p) => (p, true),
                            PeerEvent::Disconnected(p) => (p, false),
                        };
                        let (id, now) = (EngineId(p.0.clone()), now_ms());
                        let _ = self.store.availability_open(&self.net.id, &id, up, now).await;
                        Self::lock(&self.live).touches.wrote(&id, now);
                        self.emit(MeshEvent::Peer(ev)).await;
                        if up {
                            if let Ok(eid) = id.0.parse::<iroh::EndpointId>()
                                && let Err(e) = sender.join_peers(vec![eid]).await
                            {
                                tracing::debug!("mesh: gossip rejoin {}: {e}", eid.fmt_short());
                            }
                        } else {
                            Self::lock(&self.live).seen.remove(&id);
                            self.recompute("disconnect").await;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!("mesh: lease loop lagged {n} peer events; resyncing gossip");
                        let connected: Vec<iroh::EndpointId> = self
                            .net
                            .connected()
                            .into_iter()
                            .filter_map(|(id, _)| id.0.parse().ok())
                            .collect();
                        if !connected.is_empty()
                            && let Err(e) = sender.join_peers(connected).await
                        {
                            tracing::debug!("mesh: gossip resync join_peers: {e}");
                        }
                        self.recompute("lagged").await;
                    }
                    Err(_) => break,
                },
                r = peers_gen.changed() => {
                    if r.is_err() { break; }
                    let now = self.net.paired_ids();
                    let fresh: Vec<_> = now.iter().filter(|id| !known.contains(id)).copied().collect();
                    if !fresh.is_empty() {
                        let _ = sender.join_peers(fresh).await;
                    }
                    known = now;
                }
            }
        }
        // Close every open interval at its true end, not at the last flush.
        let now = now_ms();
        for (id, _) in self.net.connected() {
            let _ = self.store.availability_touch(&self.net.id, &id, now).await;
        }
        if self.is_hub()
            && let Ok(bytes) = serde_json::to_vec(&GossipMsg::LeaseRelease {
                id: self.net.id.clone(),
            })
        {
            let _ = sender.broadcast(bytes.into()).await;
            let lease = LeaseState {
                holder: None,
                since_ms: now_ms(),
                reason: "release".into(),
            };
            Self::lock(&self.live).lease = lease.clone();
            let _ = self.store.lease_log(now_ms(), None, "release").await;
            self.emit(MeshEvent::Lease(lease)).await;
        }
    }
}

/// The [`MESH_ACTOR`] actor.
#[cfg(not(target_os = "ios"))]
#[derive(kameo::Actor)]
pub struct Mesh {
    ctx: Arc<Ctx>,
}

/// Isolated production `Mesh` actor harness for integration tests: runs the exact
/// production `SetPauseAll` handler, startup `reconcile_pause_all`, and
/// `spawn_replica_watcher` without touching global mesh singletons or external relays.
#[cfg(not(target_os = "ios"))]
#[doc(hidden)]
pub struct PauseAllTestMesh {
    /// Live production [`Mesh`] actor handling [`SetPauseAll`] / [`GetPauseAll`].
    pub actor: ActorRef<Mesh>,
    /// Broadcast receiver subscribed to `MeshEvent` before startup reconcile ran.
    pub events: broadcast::Receiver<MeshEvent>,
    net: Arc<Net>,
}

#[cfg(not(target_os = "ios"))]
impl PauseAllTestMesh {
    /// Stop the actor and shut down its loopback transport cleanly.
    pub async fn shutdown(self) {
        self.actor.kill();
        let _ = self.actor.wait_for_shutdown().await;
        self.net.shutdown().await;
    }
}

/// Spawn an isolated production [`Mesh`] actor backed by `rt`, `store`, and an optional
/// `replica_handle`, running startup `reconcile_pause_all` and `spawn_replica_watcher`.
#[cfg(not(target_os = "ios"))]
#[doc(hidden)]
pub async fn start_pause_all_test_mesh(
    rt: Runtime,
    store: store::Store,
    replica_handle: Option<replica::ReplicaHandle>,
    name: &str,
) -> anyhow::Result<PauseAllTestMesh> {
    let id = identity::Identity::load_or_create(&rt.data_dir.join(DIR))?;
    let net = Net::bind_with_pq(
        net::BindOpts {
            secret: id.secret,
            relay: String::new(),
            discovery: false,
            bind_addr: Some(std::net::SocketAddr::from(([127, 0, 0, 1], 0))),
            storm_frames_per_sec: 100,
            first_seen_ms: id.first_seen_ms,
            vault: None,
            mdns: None,
        },
        id.pq_secret,
        store.clone(),
        name.to_owned(),
        HubPref::Eligible,
    )
    .await?;
    let now = now_ms();
    let (events_tx, events_rx) = broadcast::channel(64);
    let (gossip_tx, _) = broadcast::channel(16);
    let replica_cell = std::sync::OnceLock::new();
    if let Some(ref h) = replica_handle {
        let _ = replica_cell.set(h.clone());
    }
    let ctx = Arc::new(Ctx {
        config_path: rt.data_dir.join("config.yaml"),
        rt,
        cfg: Mutex::new(MeshConfig::default()),
        store,
        net: net.clone(),
        events: events_tx,
        gossip_tx,
        replica_handle: replica_cell,
        first_seen_ms: id.first_seen_ms,
        started_ms: now,
        live: Mutex::new(Live {
            lease: LeaseState {
                holder: Some(net.id.clone()),
                since_ms: now,
                reason: "test".into(),
            },
            seen: HashMap::new(),
            self_stats: EngineStats {
                id: net.id.clone(),
                uptime_since_ms: now,
                class: EngineClass::Server,
                availability_30d: 1.0,
                harnesses: vec!["native".into()],
                repos: vec![],
                display: false,
                gpu: false,
                accelerator: None,
                os: "linux".into(),
                os_name: "Linux".into(),
                arch: "x86_64".into(),
                host: name.to_owned(),
                hub_pref: HubPref::Eligible,
                class_pinned: false,
                version: Some(platform::version::get().to_owned()),
            },
            stats_hlc: String::new(),
            touches: store::Touches::new(600_000),
        }),
    });
    ctx.reconcile_pause_all().await;
    if let Some(h) = replica_handle {
        let feed = h.subscribe();
        ctx.clone().spawn_replica_watcher(&h, feed);
    }
    let actor = Mesh::spawn(Mesh { ctx });
    Ok(PauseAllTestMesh {
        actor,
        events: events_rx,
        net,
    })
}

/// The [`MESH_ACTOR`] actor (standalone stub on iOS where mesh networking is disabled).
#[cfg(target_os = "ios")]
#[derive(kameo::Actor)]
pub struct Mesh {
    _private: (),
}

#[cfg(not(target_os = "ios"))]
impl Message<Status> for Mesh {
    type Reply = Result<MeshStatus, String>;

    async fn handle(&mut self, _: Status, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ctx.status().await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<Lease> for Mesh {
    type Reply = Result<MeshLease, String>;

    async fn handle(&mut self, _: Lease, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(MeshLease {
            self_id: self.ctx.net.id.clone(),
            lease: self.ctx.lease(),
        })
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<Peers> for Mesh {
    type Reply = Result<MeshPeers, String>;

    async fn handle(&mut self, _: Peers, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ctx.peers_snapshot().await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<AddPeer> for Mesh {
    type Reply = DelegatedReply<Result<Peer, String>>;

    async fn handle(&mut self, m: AddPeer, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let c = self.ctx.clone();
        // Network round trips: off the mailbox.
        tokio::spawn(async move {
            let r = c.net.add_peer(&m.0).await.map_err(|e| format!("{e:#}"));
            if r.is_ok() {
                c.net.push_peers().await;
                c.recompute("pair").await;
            }
            tx.send(r);
        });
        reply
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<RemovePeer> for Mesh {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: RemovePeer, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.unpair(&m.0, false).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<Unpair> for Mesh {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Unpair, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.unpair(&m.id, m.reset_devices).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Mesh {
    /// [`RemovePeer`] / [`Unpair`]: tombstone, push, recompute, then the rotation.
    async fn unpair(&mut self, id: &EngineId, reset_devices: bool) -> Result<(), String> {
        self.ctx
            .net
            .remove_peer(id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        self.ctx.net.push_peers().await;
        Ctx::lock(&self.ctx.live).seen.remove(id);
        self.ctx.recompute("remove").await;
        // 183 §6.9.3 (W-28): the rotation after the tombstone; its failure leaves the unpair.
        if let Err(e) = keys::after_remove(&self.ctx.net, id, reset_devices).await {
            tracing::warn!("mesh: vault-key rotation after unpairing {id}: {e}");
        }
        Ok(())
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<ConfirmPeer> for Mesh {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: ConfirmPeer, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if !m.keep {
            // 183 R4, P2-F1: Remove is the user's unpair (tombstone, push, rotation); the list
            // entry clears inside the tombstone step, so the machine is never paired between.
            let listed = self
                .ctx
                .net
                .quarantined()
                .await
                .map_err(|e| format!("{e:#}"))?;
            if !listed.iter().any(|q| q.id == m.id) {
                return Err(format!("{} is not waiting for a confirmation", m.id));
            }
            return self.unpair(&m.id, false).await;
        }
        self.ctx
            .net
            .confirm_peer(&m.id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        self.ctx.recompute("confirm").await;
        Ok(())
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetHubPref> for Mesh {
    type Reply = Result<LeaseState, String>;

    async fn handle(&mut self, m: SetHubPref, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        runtime::write_config_value(
            &self.ctx.config_path,
            "mesh",
            "hub",
            store::hub_pref_str(m.0),
        )
        .map_err(|e| format!("write {}: {e}", self.ctx.config_path.display()))?;
        Ctx::lock(&self.ctx.cfg).hub = m.0;
        self.ctx.net.set_hub_pref(m.0);
        let s = Ctx::lock(&self.ctx.live).self_stats.clone();
        self.ctx.write_stats(s).await;
        self.ctx.recompute("hub_pref").await;
        self.ctx
            .emit(MeshEvent::Changed {
                reason: "hub_pref".into(),
            })
            .await;
        Ok(self.ctx.lease())
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetMeshName> for Mesh {
    type Reply = Result<String, String>;

    async fn handle(&mut self, m: SetMeshName, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let name = m.0.trim();
        if name.is_empty() {
            return Err("a mesh needs a name".into());
        }
        self.ctx
            .store
            .meta_set("name", name)
            .await
            .map_err(|e| format!("{e:#}"))?;
        self.ctx.flush_replica().await;
        self.ctx
            .emit(MeshEvent::Changed {
                reason: "mesh_name".into(),
            })
            .await;
        Ok(name.to_owned())
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetClass> for Mesh {
    type Reply = Result<EngineClass, String>;

    async fn handle(&mut self, m: SetClass, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let val = m.0.map(store::class_str).unwrap_or("null");
        self.ctx.write_config("class", val)?;
        Ctx::lock(&self.ctx.cfg).class = m.0;
        let class = tokio::task::spawn_blocking(move || stats::effective_class(m.0))
            .await
            .map_err(|e| format!("probe class: {e}"))?;
        let mut s = Ctx::lock(&self.ctx.live).self_stats.clone();
        s.class = class;
        s.class_pinned = m.0.is_some();
        self.ctx.write_stats(s).await;
        self.ctx.recompute("class").await;
        self.ctx
            .emit(MeshEvent::Changed {
                reason: "class".into(),
            })
            .await;
        Ok(class)
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<ForceHub> for Mesh {
    type Reply = Result<LeaseState, String>;

    async fn handle(&mut self, m: ForceHub, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let target = m.0;
        let is_self = target == self.ctx.net.id;
        if !is_self {
            let peers = self.ctx.store.peers().await.map_err(|e| format!("{e:#}"))?;
            if !peers.iter().any(|p| p.id == target) {
                return Err(format!("unknown machine {target}"));
            }
            if !self.ctx.net.connected().iter().any(|(id, _)| id == &target) {
                return Err(format!("machine {target} is offline"));
            }
            // If `mesh_force_hub` just promoted a previously-`Never` peer to `Prefer`,
            // wait briefly for its replicated `engine_stats.hub_pref` to land here.
            for _ in 0..20 {
                match self.ctx.store.candidate(&target, 0, now_ms()).await {
                    Ok(Some(c)) if c.hub_pref != HubPref::Never => break,
                    _ => tokio::time::sleep(Duration::from_millis(25)).await,
                }
            }
        }
        let at_ms = now_ms().max(self.ctx.lease().since_ms.saturating_add(1));
        self.ctx
            .store
            .hub_force_set(&target, at_ms)
            .await
            .map_err(|e| format!("{e:#}"))?;
        self.ctx.flush_replica().await;
        let _ = self.ctx.gossip_tx.send(GossipMsg::ForceHub {
            target: target.clone(),
            at_ms,
        });
        self.ctx.recompute("force").await;
        self.ctx
            .emit(MeshEvent::Changed {
                reason: "hub_force".into(),
            })
            .await;
        Ok(self.ctx.lease())
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<GetPauseAll> for Mesh {
    type Reply = Result<Option<runtime::PauseAll>, String>;

    async fn handle(&mut self, _: GetPauseAll, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ctx
            .store
            .pause_all_get()
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetPauseAll> for Mesh {
    type Reply = Result<runtime::PauseAll, String>;

    async fn handle(&mut self, m: SetPauseAll, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let state = m.0.normalized();
        self.ctx
            .store
            .pause_all_set(&state)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let _ = self.ctx.rt.pause_all_gate().set(state.clone());
        let ctx = self.ctx.clone();
        tokio::spawn(async move {
            ctx.flush_replica().await;
        });
        self.ctx
            .emit(MeshEvent::Changed {
                reason: "pause_all".into(),
            })
            .await;
        Ok(state)
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<PairingString> for Mesh {
    type Reply = Result<String, String>;

    async fn handle(
        &mut self,
        _: PairingString,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let s = self.ctx.net.pairing_string().await;
        // 183 §6.8: `t mesh pair` also lets nearby machines find this one for the pair window.
        nearby::open_window(&self.ctx.net);
        Ok(s)
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<RemoteTicket> for Mesh {
    type Reply = Result<String, String>;

    async fn handle(&mut self, m: RemoteTicket, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(self.ctx.net.remote_ticket(m.ttl_ms).await)
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<ListStats> for Mesh {
    type Reply = Result<Vec<EngineStats>, String>;

    async fn handle(&mut self, _: ListStats, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ctx.store.stats().await.map_err(|e| e.to_string())
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<Subscribe> for Mesh {
    type Reply = broadcast::Receiver<MeshEvent>;

    async fn handle(&mut self, _: Subscribe, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ctx.events.subscribe()
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<Nearby> for Mesh {
    type Reply = Result<Vec<NearbyEngine>, String>;

    async fn handle(&mut self, _: Nearby, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        Ok(nearby::list(&self.ctx.net))
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<NearbyWatch> for Mesh {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: NearbyWatch, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        nearby::watch(&self.ctx.net, m.0).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<PairNearby> for Mesh {
    type Reply = DelegatedReply<Result<PairCeremony, String>>;

    async fn handle(&mut self, m: PairNearby, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let net = self.ctx.net.clone();
        // Network round trips: off the mailbox.
        tokio::spawn(async move { tx.send(nearby::pair(&net, &m.0).await) });
        reply
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<PairAnswer> for Mesh {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: PairAnswer, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        nearby::answer(&self.ctx.net, m.ceremony, m.accept).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetMessaging> for Mesh {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: SetMessaging, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let mut off = self.ctx.cfg().messaging_off;
        off.retain(|id| *id != m.id.0);
        if !m.on {
            off.push(m.id.0);
        }
        self.ctx
            .write_config("messaging_off", &serde_json::json!(off).to_string())?;
        Ctx::lock(&self.ctx.cfg).messaging_off = off.clone();
        set_messaging_off(off);
        Ok(())
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetNearby> for Mesh {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: SetNearby, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ctx
            .write_config("nearby", if m.0 { "true" } else { "false" })?;
        Ctx::lock(&self.ctx.cfg).nearby = m.0;
        nearby::allow(&self.ctx.net, m.0)
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<Rename> for Mesh {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Rename, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let name = m.name.trim();
        if name.is_empty() {
            return Err("a machine needs a name".into());
        }
        let r = if m.id == self.ctx.net.id {
            self.ctx
                .write_config("name", &serde_json::json!(name).to_string())?;
            Ctx::lock(&self.ctx.cfg).name = name.to_owned();
            set_self_name(name);
            // 187: MCP homes show this name.
            ::tools::set_machine(&m.id.0, name);
            self.ctx.net.rename(name).await
        } else {
            self.ctx.net.rename_peer(&m.id, name).await
        }
        .map_err(|e| format!("{e:#}"));
        if r.is_ok() {
            self.ctx.flush_replica().await;
            self.ctx
                .emit(MeshEvent::Changed {
                    reason: "rename".into(),
                })
                .await;
        }
        r
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<PreviewUnpair> for Mesh {
    type Reply = Result<UnpairPreview, String>;

    async fn handle(
        &mut self,
        m: PreviewUnpair,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        keys::unpair_preview(&self.ctx.net, &m.0)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<RotateVault> for Mesh {
    type Reply = Result<secrets::RotationState, String>;

    async fn handle(&mut self, _: RotateVault, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        keys::rotate(&self.ctx.net).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<DocsGate> for Mesh {
    type Reply = DocsGateState;

    async fn handle(&mut self, _: DocsGate, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ctx.docs_gate().await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<RemovedPeers> for Mesh {
    type Reply = Vec<EngineId>;

    async fn handle(&mut self, _: RemovedPeers, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        // A failed read re-homes nothing this pass; the next pass retries.
        self.ctx.store.removed_peers().await.unwrap_or_else(|e| {
            tracing::warn!("mesh: removed peers: {e:#}");
            Vec::new()
        })
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetWindowHandler> for Mesh {
    type Reply = ();

    async fn handle(
        &mut self,
        m: SetWindowHandler,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.ctx.net.set_window_handler(m.0);
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<DialWindow> for Mesh {
    type Reply = DelegatedReply<Result<iroh::endpoint::Connection, String>>;

    async fn handle(&mut self, m: DialWindow, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let net = self.ctx.net.clone();
        // Network round trip: off the mailbox.
        tokio::spawn(async move {
            let res = net.dial_window(&m.0).await.map_err(|e| format!("{e:#}"));
            tx.send(res);
        });
        reply
    }
}

/// The plugin: reads `mesh`, opens the store, binds the endpoint, spawns
/// [`Mesh`] as [`MESH_ACTOR`], hands the transport to the replica plugin,
/// registers the `mesh_peers` tool once the registry is up.
pub struct MeshPlugin;

/// Declare wire contracts before starting producers, including disabled services.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<MeshEvent>().await
}

#[cfg(not(target_os = "ios"))]
#[async_trait::async_trait]
impl runtime::Plugin for MeshPlugin {
    fn name(&self) -> &'static str {
        "mesh"
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        // SIGTERM: release the lease gracefully (67 §4.6), then stop — armed
        // before anything below can bail out, so a mesh without its store
        // still stops cleanly. macOS `willSleep` has no platform hook yet.
        let stop = rt.shutdown.clone();
        tokio::spawn(async move {
            if platform::process::stop_signal().await.is_ok() {
                tracing::warn!(
                    "exiting: SIGTERM (mesh plugin releases the lease and cancels shutdown)"
                );
                stop.cancel();
            }
        });
        let cfg: MeshConfig = rt.section("mesh").unwrap_or_else(|e| {
            tracing::debug!("no [mesh] config section, using defaults: {e}");
            MeshConfig::default()
        });
        let dir = rt.data_dir.join(DIR);
        let identity = match identity::Identity::load_or_create(&dir) {
            Ok(i) => i,
            Err(e) => {
                tracing::warn!("mesh unavailable: {e:#}");
                return Ok(());
            }
        };
        let store = match store::Store::open(&rt.data_dir.join(DB), identity.id()).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("mesh unavailable: {e:#}");
                return Ok(());
            }
        };
        let name = match cfg.name.trim() {
            "" => platform::process::hostname().to_owned(),
            n => n.to_owned(),
        };
        set_self_name(&name);
        set_self_id(&identity.id().0);
        // 187: MCP servers start only on their home engine.
        ::tools::set_machine(&identity.id().0, &name);
        ::tools::set_paired_check(|| {
            NET.get()
                .map(|n| n.paired_ids().iter().map(ToString::to_string).collect())
        });
        let net = match Net::bind_with_pq(
            net::BindOpts {
                secret: identity.secret,
                relay: cfg.relay.clone(),
                discovery: cfg.discovery,
                bind_addr: cfg.bind,
                storm_frames_per_sec: cfg.storm_frames_per_sec,
                first_seen_ms: identity.first_seen_ms,
                vault: None,
                mdns: None,
            },
            identity.pq_secret,
            store.clone(),
            name,
            cfg.hub,
        )
        .await
        {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!("mesh unavailable: {e:#}");
                return Ok(());
            }
        };
        tracing::info!(
            "mesh: engine {} on relay {} (discovery {})",
            net.id,
            cfg.relay,
            cfg.discovery
        );
        let _ = NET.set(net.clone());
        // 187: the paired set is known from here on: place servers homed on an engine that left.
        ::tools::peers_changed();
        // 183 §6.2, §6.8: the deny list and the Nearby switch, from config.
        set_messaging_off(cfg.messaging_off.clone());
        nearby::configure(&net, cfg.nearby, cfg.pair_window_secs);
        // 183 §5.6: the machine facts carry this engine's mesh name.
        platform::process::set_machine_name(&net.name());
        // 79 §6.6: secrets stamps its replicated rows with the engine id; it starts
        // before us and cannot ask the mesh (mesh depends on secrets), so we tell it.
        tokio::spawn(tell_secrets_engine(rt.clone(), net.id.clone()));
        // 225: the seal gate names this engine in its prompts and sealed errors.
        if let Some(g) = secrets::seal::installed() {
            g.set_identity(&net.id.0, &net.name());
        }
        // 183 §6.9: the vault the key frames and the rotation move keys in, and the key tick
        // (member rule, missing-key requests, the rotation's peer list) until shutdown.
        // P2-F1: the tick (and its paired-set refresh: unpair enforcement) runs from the start,
        // vault or not; the vault joins when it opens, `keys::start` before any tick uses it.
        let (n, rt2) = (net.clone(), rt.clone());
        tokio::spawn(async move {
            // 225: a sealed vault joins when it is unsealed, not never.
            let vault = secrets::handle_when_open(&rt2);
            tokio::pin!(vault);
            let mut waiting = true;
            let mut every = tokio::time::interval(keys::TICK);
            loop {
                tokio::select! {
                    () = rt2.shutdown.cancelled() => return,
                    v = &mut vault, if waiting => {
                        waiting = false;
                        if let Some(v) = v {
                            n.set_vault(v);
                            keys::start(&n).await;
                        }
                    }
                    _ = every.tick() => keys::tick(&n, now_ms()).await,
                }
            }
        });

        // 69 decision 8: the mesh's name defaults to the first engine's own.
        // Written after the attach (below) so the trigger captures it, and only
        // by an engine that starts alone: a joiner (peers at start) takes the
        // row replication brings. Two defaults meeting at pairing time are
        // ranked by identity age in `Store::meta_default` (79 smoke bug 5).
        let alone = store.peers().await.map(|p| p.is_empty()).unwrap_or(false);

        let (events, _) = broadcast::channel(256);
        let (gossip_tx, _) = broadcast::channel(64);
        let started_ms = now_ms();
        let machine = platform::process::machine();
        let initial_class = cfg.class.unwrap_or(EngineClass::Desktop);
        let initial_stats = EngineStats {
            id: net.id.clone(),
            uptime_since_ms: started_ms,
            class: initial_class,
            availability_30d: 1.0,
            harnesses: vec!["native".into()],
            repos: vec![],
            display: false,
            gpu: false,
            accelerator: None,
            os: machine.os.into(),
            os_name: machine.os_name.clone(),
            arch: machine.arch.into(),
            host: machine.host.clone(),
            hub_pref: cfg.hub,
            class_pinned: cfg.class.is_some(),
            version: Some(platform::version::get().to_owned()),
        };
        // Spawn `stats::probe` (`pmset` + git walk) asynchronously so it never blocks
        // `MeshPlugin::start`; the background attach task joins it and writes the full row.
        let probe_task = {
            let (id, data_dir, workspaces, class) = (
                net.id.clone(),
                rt.data_dir.clone(),
                cfg.workspaces.clone(),
                cfg.class,
            );
            tokio::task::spawn_blocking(move || {
                stats::probe(id, started_ms, &data_dir, &workspaces, class)
            })
        };
        // Written after the attach (below): a row that lands before the replica
        // is up never fires a trigger and only its later column writes ship —
        // a partial row every peer refuses (69 smoke: no peer could elect us).
        let stats_hlc = String::new();
        let ctx = Arc::new(Ctx {
            rt: rt.clone(),
            cfg: Mutex::new(cfg.clone()),
            config_path: rt.data_dir.join("config.yaml"),
            store,
            net: net.clone(),
            events,
            gossip_tx,
            replica_handle: std::sync::OnceLock::new(),
            first_seen_ms: identity.first_seen_ms,
            started_ms,
            live: Mutex::new(Live {
                lease: LeaseState {
                    holder: None,
                    since_ms: started_ms,
                    reason: "start".into(),
                },
                seen: HashMap::new(),
                self_stats: initial_stats.clone(),
                stats_hlc,
                touches: store::Touches::new(cfg.availability_flush_secs * 1000),
            }),
        });

        let actor = Mesh::spawn(Mesh { ctx: ctx.clone() });
        actor.register(MESH_ACTOR)?;

        // 183 §6.8: Nearby list and pairing ceremony changes onto the bus.
        let (c, mut nearby_events) = (ctx.clone(), net.nearby_events());
        tokio::spawn(async move {
            loop {
                match nearby_events.recv().await {
                    Ok(ev) => c.emit(ev).await,
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        // The replica plugin starts concurrently: attach when it is up (bounded — a slimmer
        // plugin set may never start it), join `stats::probe`, then write the start-up rows.
        let (c, name, fallback_stats) = (ctx.clone(), net.name(), initial_stats);
        tokio::spawn(async move {
            let (replica, probed) = tokio::join!(
                tokio::time::timeout(
                    ATTACH_WAIT,
                    c.rt.lookup_when::<replica::Replica>(replica::REPLICA_ACTOR),
                ),
                probe_task,
            );
            let stats = probed.unwrap_or(fallback_stats);
            let mut handle = None;
            let mut feed = None;
            if matches!(replica, Ok(Some(_))) {
                match replica::attach(
                    c.store.pool(),
                    &["peers", "engine_stats", "availability", "mesh_meta"],
                )
                .await
                {
                    Ok(h) => {
                        tracing::info!(
                            "mesh: peers/engine_stats/availability/mesh_meta replicated"
                        );
                        // Subscribe immediately after attach (before `write_stats` / `recompute`)
                        // and clear any pre-subscribe availability cache entries so no early
                        // replicated batch can leave stale availability cached.
                        feed = Some(h.subscribe());
                        c.store.invalidate_availability_cache();
                        let _ = c.replica_handle.set(h.clone());
                        handle = Some(h);
                    }
                    Err(e) => tracing::info!("mesh: replication unavailable ({e}); local only"),
                }
            }
            if alone && let Err(e) = c.store.meta_default("name", &name, c.first_seen_ms).await {
                tracing::warn!("mesh: mesh_meta name: {e:#}");
            }
            // Reconcile replicated `mesh_meta["pause_all"]` with local persisted gate at startup.
            c.reconcile_pause_all().await;
            let class_changed = stats.class != initial_class;
            c.write_stats(stats).await;
            if class_changed {
                c.recompute("stats").await;
            }
            // Our own stats row, whole, to peers that dropped columns of it as
            // unknown on an older build and recorded the batch anyway (sync
            // never re-sends it; an unchanged rewrite logs nothing): once at
            // start under a fresh stamp, then on each connect under its clocks
            // (a no-op where it already landed).
            if let Some(h) = handle {
                let id = c.net.id.0.clone();
                if let Err(e) = h.restamp_own_stats(&id).await {
                    tracing::warn!("mesh: engine_stats restamp: {e:#}");
                }
                // Consume incoming replicated updates so mesh_meta / engine_stats /
                // peers / availability changes trigger immediate cache invalidation,
                // lease recomputation, and MeshEvent::Changed.
                if let Some(feed) = feed {
                    c.clone().spawn_replica_watcher(&h, feed);
                }
                reannounce_on_connect_with(&c.rt, h, "engine_stats", "id = ?", id, None);
            }
        });

        // The transport, to the replica plugin whenever it comes up.
        let (rt2, transport) = (rt.clone(), net.clone());
        tokio::spawn(async move {
            if let Some(replica) = rt2
                .lookup_when::<replica::Replica>(replica::REPLICA_ACTOR)
                .await
            {
                let t: Arc<dyn replica::Transport> = transport;
                let _ = replica.ask(replica::RegisterTransport(t)).await;
            }
        });

        // Background loops, all ending on shutdown; the lease loop releases first.
        let cancel = rt.shutdown.child_token();
        tokio::spawn(net.clone().run_connector(cancel.clone()));
        let (c, compact_cancel) = (ctx.clone(), cancel.clone());
        tokio::spawn(async move {
            let first = tokio::time::Instant::now() + Duration::from_secs(120);
            let mut every = tokio::time::interval_at(first, Duration::from_secs(3600));
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut indexes_ensured = false;
            loop {
                tokio::select! {
                    _ = compact_cancel.cancelled() => break,
                    _ = every.tick() => {
                        match c.store.compact_availability(now_ms()).await {
                            Ok(r) if r.expired > 0 || r.merged > 0 => {
                                tracing::info!(
                                    expired = r.expired,
                                    merged = r.merged,
                                    "mesh: compacted availability ledger"
                                );
                            }
                            Ok(_) => {}
                            Err(e) => tracing::warn!("mesh: compact availability: {e:#}"),
                        }
                        if !indexes_ensured {
                            match c.store.ensure_availability_indexes().await {
                                Ok(()) => indexes_ensured = true,
                                Err(e) => {
                                    tracing::warn!("mesh: ensure availability indexes: {e:#}");
                                }
                            }
                        }
                    }
                }
            }
        });
        let c = ctx.clone();
        tokio::spawn(async move {
            let mut every =
                tokio::time::interval(Duration::from_secs(cfg.capabilities_secs.max(30)));
            every.tick().await;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = every.tick() => c.refresh_stats().await,
                }
            }
        });
        let (c, n, stop) = (ctx.clone(), net.clone(), rt.shutdown.clone());
        tokio::spawn(async move {
            c.run_lease(stop.child_token()).await;
            n.shutdown().await;
        });
        // 184 §8.1: the docs gate pass on every frame, connect, disconnect and lease change, and
        // every tick (heard_ms, staleness); a flip is sent to every connected peer, and published
        // on the engine bus (a Rust-only `DocsGateState`) so the document actor reroutes at once.
        // A lone engine has nobody to tell (its `DocsGate` still answers, computed per ask).
        let (c, stop) = (ctx.clone(), rt.shutdown.clone());
        tokio::spawn(async move {
            let mut every = tokio::time::interval(keys::TICK);
            let mut last = None;
            loop {
                tokio::select! {
                    () = stop.cancelled() => break,
                    _ = every.tick() => {}
                    () = c.net.docs.changed.notified() => {}
                }
                if !c.net.paired_ids().is_empty() {
                    let s = c.docs_gate().await;
                    if last.replace(s.homes_on) != Some(s.homes_on) {
                        c.rt.publish(s).await;
                    }
                }
            }
        });
        // 182 M2a: with paired peers, the first sync gates task work here (no dispatch,
        // sweep, owner write or desk-turn resume on stale rows) until every connected
        // peer's first replica exchange completed, or `lapse_secs` passed with none.
        if !net.paired_ids().is_empty() {
            set_synced(false);
            let (n, lapse, stop) = (
                net.clone(),
                ctx.cfg().lapse_secs.max(1),
                rt.shutdown.clone(),
            );
            tokio::spawn(async move {
                let start = tokio::time::Instant::now();
                let mut every = tokio::time::interval(Duration::from_secs(1));
                loop {
                    tokio::select! {
                        () = stop.cancelled() => return,
                        _ = every.tick() => {}
                    }
                    let connected = n.connected();
                    let waited = start.elapsed().as_secs();
                    let why = if connected.is_empty() {
                        (waited >= lapse).then_some("no peer connected")
                    } else if connected
                        .iter()
                        .all(|(id, _)| replica::caught_up_with(&id.0))
                    {
                        Some("caught up with every connected peer")
                    } else {
                        // ponytail: a peer that never completes its first exchange (an
                        // incompatible build) stops gating after 5 × lapse_secs.
                        (waited >= 5 * lapse)
                            .then_some("timed out waiting for a peer's first exchange")
                    };
                    if let Some(why) = why {
                        tracing::info!(
                            "182: first sync done after {waited} s ({why}); task work starts"
                        );
                        set_synced(true);
                        return;
                    }
                }
            });
        }
        let rt2 = rt.clone();
        tokio::spawn(async move {
            if let Some(reg) = rt2
                .lookup_when::<::tools::ToolRegistry>(::tools::REGISTRY_ACTOR)
                .await
            {
                tools::register(&reg).await;
            }
        });
        Ok(())
    }
}

/// The mesh actor; `None` before the plugin started or when its store failed.
pub fn actor() -> Option<ActorRef<Mesh>> {
    ActorRef::<Mesh>::lookup(MESH_ACTOR).ok().flatten()
}

/// Hand this engine's id to the secrets actor ([`secrets::SetEngine`]) once the vault is open
/// and the actor is registered (including after a late unseal).
#[cfg(not(target_os = "ios"))]
#[doc(hidden)]
pub async fn tell_secrets_engine(rt: Runtime, id: EngineId) {
    if let Some(s) = secrets::actor_when_open(&rt).await {
        let _ = s.tell(secrets::SetEngine(id.0)).await;
    }
}

/// Invalidate cached `availability_30d` entries touched by incoming replicated changes.
#[cfg(not(target_os = "ios"))]
fn invalidate_replicated_availability(store: &store::Store, changes: &[replica::Change]) {
    for ch in changes {
        if ch.table != "availability" {
            continue;
        }
        // `availability.id` is `observer|subject|from_ms`.
        if let Some(subject) = ch.pk.split('|').nth(1).filter(|s| !s.is_empty()) {
            store.invalidate_availability_subject(&EngineId(subject.to_owned()));
        } else {
            store.invalidate_availability_cache();
            return;
        }
    }
}

/// Classify an incoming replicated change batch for the mesh plugin.
///
/// Returns `(need_recompute, changed_reason)`:
/// - `need_recompute`: whether the hub lease should be recomputed immediately
/// - `changed_reason`: the `MeshEvent::Changed { reason }` to emit, if any
#[cfg(any(not(target_os = "ios"), test))]
fn replica_change_effect(changes: &[replica::Change]) -> (bool, Option<&'static str>) {
    let mut need_recompute = false;
    let mut reason: Option<&'static str> = None;
    for ch in changes {
        match ch.table.as_str() {
            "mesh_meta" => match ch.pk.as_str() {
                "hub_force" => {
                    need_recompute = true;
                    reason = Some("hub_force");
                }
                "pause_all" => {
                    reason = Some("pause_all");
                }
                "name" => {
                    reason = Some("mesh_name");
                }
                _ => {
                    reason.get_or_insert("replica");
                }
            },
            "engine_stats" => {
                need_recompute = true;
                match ch.column.as_deref() {
                    Some("hub_pref") => reason = Some("hub_pref"),
                    Some("class" | "class_pinned") => reason = Some("class"),
                    _ => {
                        reason.get_or_insert("replica");
                    }
                }
            }
            "peers" => match ch.column.as_deref() {
                None => {
                    need_recompute = true;
                    reason.get_or_insert("replica");
                }
                Some("name") => {
                    reason = Some("rename");
                }
                Some("hub_pref") => {
                    need_recompute = true;
                    reason = Some("hub_pref");
                }
                Some("removed_ms") => {
                    need_recompute = true;
                    reason.get_or_insert("replica");
                }
                _ => {}
            },
            _ => {}
        }
    }
    (need_recompute, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// XTICK: before the plugin starts, "peered" is the stored paired set —
    /// this engine's own row, a tombstone and a quarantined row are no peer.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn stored_paired_leaves_out_self_tombstones_and_quarantine() {
        let dir = tempfile::tempdir().unwrap();
        let me = identity::Identity::load_or_create(&dir.path().join(DIR))
            .unwrap()
            .id();
        assert_eq!(stored_self_id(dir.path()).as_deref(), Some(me.0.as_str()));
        let store = store::Store::open(&dir.path().join(DB), me.clone())
            .await
            .unwrap();
        let pool = store.pool();
        for (id, removed) in [(me.0.as_str(), None), ("gone", Some(2)), ("held", None)] {
            sqlx::query(
                "INSERT OR REPLACE INTO peers (id, name, added_ms, removed_ms) VALUES (?, ?, 1, ?)",
            )
            .bind(id)
            .bind(id)
            .bind(removed)
            .execute(pool)
            .await
            .unwrap();
        }
        sqlx::query("INSERT INTO peer_origin (id, by_engine, at_ms, quarantined) VALUES ('held', 'x', 1, 1)")
            .execute(pool)
            .await
            .unwrap();
        assert!(has_stored_peers(dir.path()).await, "raw rows");
        assert!(!has_stored_paired(dir.path()).await);
        sqlx::query("INSERT INTO peers (id, name, added_ms) VALUES ('live', 'live', 1)")
            .execute(pool)
            .await
            .unwrap();
        assert!(has_stored_paired(dir.path()).await);
    }

    /// 79 §6.6 (was roster→secrets, now mesh→secrets): once the mesh has its id,
    /// the secrets actor stamps the rows it writes with it, not the hostname.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn secrets_learns_the_engine_id_from_mesh() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
        let vault = Arc::new(
            secrets::Vault::open(dir.path(), secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let a = secrets::SecretsActor::spawn(secrets::SecretsActor::new(
            vault,
            rt.clone(),
            Duration::from_secs(10),
        ));
        a.register(secrets::SECRETS_ACTOR).unwrap();
        tell_secrets_engine(rt, EngineId("engine-f3".into())).await;

        let asker = a.clone();
        tokio::spawn(async move {
            asker
                .ask(secrets::Request {
                    session: runtime::SessionId::new(),
                    title: None,
                    fields: vec![secrets::SecretRequestField {
                        name: "TOKEN".into(),
                        label: "a token".into(),
                        masked: true,
                        current: None,
                        note: None,
                    }],
                    id: None,
                    expires: None,
                })
                .await
        });
        let row = loop {
            let rows = a
                .ask(secrets::ListRequests {
                    unanswered_only: true,
                })
                .await
                .unwrap();
            if let Some(r) = rows.into_iter().next() {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(row.engine, "engine-f3");
    }

    fn seen(id: &str, schema: u32, first_ms: u64, heard_ms: Option<u64>) -> store::DocsSeen {
        store::DocsSeen {
            id: EngineId(id.into()),
            docs_schema: schema,
            homes_on: false,
            first_ms,
            heard_ms,
        }
    }

    /// 184 §8.1, Sky Q5: a peer counts unless last heard (never heard: first listed) 7 days ago or
    /// more; a counted peer below `DOCS_SCHEMA`, or never heard, keeps the floor down.
    #[test]
    fn the_floor_counts_every_peer_heard_within_seven_days() {
        let now = 100 * 86_400_000;
        let day = 86_400_000;
        let ids = |v: &[&str]| v.iter().map(|s| EngineId((*s).into())).collect::<Vec<_>>();
        assert!(docs_floor(&[], &[], now), "a lone engine: on");
        let new = seen("new", DOCS_SCHEMA, now - day, Some(now - 1));
        assert!(docs_floor(&ids(&["new"]), std::slice::from_ref(&new), now));
        // Never heard, listed an hour ago: counted as 0, off until heard.
        let quiet = seen("quiet", 0, now - 3_600_000, None);
        assert!(!docs_floor(
            &ids(&["new", "quiet"]),
            &[new.clone(), quiet],
            now
        ));
        // An old build last heard 6 days ago counts; at exactly 7 days it stops counting.
        let old = |heard| seen("old", 0, now - 30 * day, Some(heard));
        assert!(!docs_floor(
            &ids(&["new", "old"]),
            &[new.clone(), old(now - 6 * day)],
            now
        ));
        assert!(docs_floor(
            &ids(&["new", "old"]),
            &[new.clone(), old(now - DOCS_STALE_MS)],
            now
        ));
        // Never heard and listed 7 days ago: stale too.
        let gone = seen("gone", 0, now - 8 * day, None);
        assert!(docs_floor(
            &ids(&["new", "gone"]),
            &[new.clone(), gone],
            now
        ));
        // A paired engine with no row yet fails closed.
        assert!(!docs_floor(&ids(&["new", "unlisted"]), &[new], now));
        // A schema-1 engine (the 69 docs) is below the floor.
        assert!(!docs_floor(
            &ids(&["one"]),
            &[seen("one", 1, now, Some(now))],
            now
        ));
    }

    /// 184 §8.1, fail-closed: the holder's own floor decides; a follower needs the holder's frame
    /// saying on and its own floor; no holder or no frame is off.
    #[test]
    fn homes_are_on_only_when_the_holder_and_the_floor_agree() {
        assert!(docs_homes_on(true, true, None), "the holder: its floor");
        assert!(!docs_homes_on(false, true, None));
        assert!(docs_homes_on(true, false, Some(true)));
        assert!(
            !docs_homes_on(true, false, Some(false)),
            "the holder says off"
        );
        assert!(
            !docs_homes_on(true, false, None),
            "no frame from the holder yet"
        );
        assert!(!docs_homes_on(false, false, Some(true)), "own floor fails");
    }

    #[test]
    fn mesh_event_changed_wire_shape() {
        let ev = MeshEvent::Changed {
            reason: "mesh_name".into(),
        };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "type": "changed",
                "data": { "reason": "mesh_name" }
            })
        );
    }

    #[test]
    fn replica_change_effect_classifies_mesh_tables() {
        let mk = |table: &str, pk: &str, col: Option<&str>| replica::Change {
            table: table.into(),
            pk: pk.into(),
            column: col.map(str::to_string),
            value: None,
            hlc: replica::Hlc {
                wall_ms: 1,
                counter: 0,
                origin: replica::PeerId("p".into()),
            },
            deleted: false,
        };
        assert_eq!(
            replica_change_effect(&[mk("mesh_meta", "name", Some("value"))]),
            (false, Some("mesh_name"))
        );
        assert_eq!(
            replica_change_effect(&[mk("mesh_meta", "hub_force", Some("value"))]),
            (true, Some("hub_force"))
        );
        assert_eq!(
            replica_change_effect(&[mk("engine_stats", "a", Some("hub_pref"))]),
            (true, Some("hub_pref"))
        );
        assert_eq!(
            replica_change_effect(&[mk("engine_stats", "a", Some("class"))]),
            (true, Some("class"))
        );
        assert_eq!(
            replica_change_effect(&[mk("peers", "a", Some("name"))]),
            (false, Some("rename"))
        );
        assert_eq!(
            replica_change_effect(&[mk("availability", "a", Some("state"))]),
            (false, None)
        );
    }

    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn status_uses_availability_cache_and_peers_and_lease_skip_availability() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
        let id = identity::Identity::load_or_create(&dir.path().join(DIR)).unwrap();
        let store = store::Store::open(&dir.path().join(DB), id.id())
            .await
            .unwrap();
        let net = Net::bind_with_pq(
            net::BindOpts {
                secret: id.secret,
                relay: "none".into(),
                discovery: false,
                bind_addr: Some("127.0.0.1:0".parse().unwrap()),
                storm_frames_per_sec: 50,
                first_seen_ms: id.first_seen_ms,
                vault: None,
                mdns: None,
            },
            id.pq_secret,
            store.clone(),
            "test-box".into(),
            HubPref::Eligible,
        )
        .await
        .unwrap();

        let peer = EngineId("peer-1".into());
        let now = now_ms();
        let mk_stats = |eid: EngineId| EngineStats {
            id: eid,
            uptime_since_ms: now,
            class: EngineClass::Server,
            availability_30d: 1.0,
            harnesses: vec!["native".into()],
            repos: vec![],
            display: false,
            gpu: false,
            accelerator: None,
            os: "linux".into(),
            os_name: "Linux".into(),
            arch: "x86_64".into(),
            host: "host".into(),
            hub_pref: HubPref::Eligible,
            class_pinned: false,
            version: Some(platform::version::get().to_owned()),
        };
        store
            .put_stats(&mk_stats(net.id.clone()), HubPref::Eligible, now, now)
            .await
            .unwrap();
        store
            .put_stats(&mk_stats(peer.clone()), HubPref::Eligible, now, now)
            .await
            .unwrap();
        store
            .availability_open(&net.id, &peer, true, now.saturating_sub(10_000))
            .await
            .unwrap();
        store.availability_touch(&net.id, &peer, now).await.unwrap();

        let (events, _) = broadcast::channel(16);
        let (gossip_tx, _) = broadcast::channel(16);
        let ctx = Arc::new(Ctx {
            rt,
            cfg: Mutex::new(MeshConfig::default()),
            config_path: dir.path().join("config.yaml"),
            store: store.clone(),
            net: net.clone(),
            events,
            gossip_tx,
            replica_handle: std::sync::OnceLock::new(),
            first_seen_ms: id.first_seen_ms,
            started_ms: now,
            live: Mutex::new(Live {
                lease: LeaseState {
                    holder: Some(net.id.clone()),
                    since_ms: now,
                    reason: "elected".into(),
                },
                seen: HashMap::new(),
                self_stats: mk_stats(net.id.clone()),
                stats_hlc: String::new(),
                touches: store::Touches::new(600_000),
            }),
        });
        let actor = Mesh::spawn(Mesh { ctx });

        // Cold cache: Peers and Lease never touch availability.
        assert_eq!(store.availability_db_queries(), 0);
        let lease = actor.ask(Lease).await.unwrap();
        assert_eq!(lease.self_id, net.id);
        assert_eq!(lease.lease.holder.as_ref(), Some(&net.id));
        let peers_snap = actor.ask(Peers).await.unwrap();
        assert_eq!(peers_snap.self_id, net.id);
        assert_eq!(peers_snap.lease, lease.lease);
        assert_eq!(store.availability_db_queries(), 0);

        // First Status call queries availability once per engine_stats row (2 rows).
        let st1 = actor.ask(Status).await.unwrap();
        assert_eq!(st1.stats.len(), 2);
        assert_eq!(store.availability_db_queries(), 2);

        // Subsequent Status calls hit the cache: zero additional availability queries.
        for _ in 0..5 {
            let st = actor.ask(Status).await.unwrap();
            assert_eq!(st.stats, st1.stats);
        }
        assert_eq!(store.availability_db_queries(), 2);

        // Incoming replicated availability change invalidates only that subject.
        let ch = replica::Change {
            table: "availability".into(),
            pk: format!("other|{}|1000", peer.0),
            column: Some("to_ms".into()),
            value: None,
            hlc: replica::Hlc {
                wall_ms: 1,
                counter: 0,
                origin: replica::PeerId("other".into()),
            },
            deleted: false,
        };
        invalidate_replicated_availability(&store, &[ch]);
        let _ = actor.ask(Status).await.unwrap();
        assert_eq!(
            store.availability_db_queries(),
            3,
            "only the invalidated peer should be recomputed"
        );

        net.shutdown().await;
    }
}
