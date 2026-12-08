//! Per-node update status (`node_update_status` and `node_update_status_all`).
//!
//! `node_update_status { peer: Option<String> }` returns this engine's own
//! status when `peer` is `None` (or empty / this engine's id), or forwards to
//! `peer` over the mesh (`theuth/rpc/1`) with a bounded ~5 s timeout.
//!
//! An unreachable or timed-out peer ALWAYS returns `Ok(NodeUpdateStatus)` with
//! `state: NodeUpdateState::Unreachable`, `can_update: false`, and
//! `reason: Some("unreachable: <why>")` — never an RPC error.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use jsonrpsee::Extensions;
use replica::{PeerId, Transport};
use rpc_core::send;
use serde::{Deserialize, Serialize};

use crate::detect::InstallKind;
use crate::{LocalStatusSnapshotReq, RecordLatest, UpdateActor, UpdateReady};

/// Bounded per-peer timeout when forwarding update status over the mesh.
pub const PEER_STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// High-level update state for a node (`node_update_status` / `node_update_status_all`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum NodeUpdateState {
    /// Running the latest eligible release (or no newer release observed yet).
    UpToDate,
    /// A newer eligible release is available to download and install.
    Available,
    /// A newer release is already staged/applied on disk, awaiting restart.
    Applied,
    /// An update install/restart is currently in progress.
    Updating,
    /// Peer is offline, not connected, or timed out.
    Unreachable,
}

/// Per-node update status returned by `node_update_status` and `node_update_status_all`.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct NodeUpdateStatus {
    /// Mesh engine id (`""` on a lone engine with no mesh).
    pub peer: String,
    /// Display name of the node (mesh name or hostname).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub name: Option<String>,
    /// Reachability and update lifecycle state.
    pub state: NodeUpdateState,
    /// Currently running engine version (`None` when unreachable and unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub current_version: Option<String>,
    /// Latest available eligible release for this engine's `(platform, install_kind)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub latest_version: Option<String>,
    /// `true` when `latest_version` is already installed on disk awaiting restart.
    #[serde(default)]
    pub applied: bool,
    /// Detected install kind of the running binary (`None` when unreachable or legacy peer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub install_kind: Option<InstallKind>,
    /// Whether this engine can self-update and restart remotely via `update_apply`.
    pub can_update: bool,
    /// Human-readable reason when `can_update` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub reason: Option<String>,
}

impl NodeUpdateStatus {
    /// Build an `unreachable` row for a peer that is offline, disconnected, or timed out.
    pub fn unreachable(
        peer: impl Into<String>,
        name: Option<String>,
        current_version: Option<String>,
        why: impl std::fmt::Display,
    ) -> Self {
        let why_str = why.to_string();
        let reason = if why_str.starts_with("unreachable:") {
            why_str
        } else {
            format!("unreachable: {why_str}")
        };
        Self {
            peer: peer.into(),
            name,
            state: NodeUpdateState::Unreachable,
            current_version,
            latest_version: None,
            applied: false,
            install_kind: None,
            can_update: false,
            reason: Some(reason),
        }
    }
}

/// Snapshot of local + mesh peer metadata used by `node_update_status` and `node_update_status_all`.
struct MeshView {
    self_id: String,
    self_name: String,
    /// `(peer_id, peer_name, known_version)`.
    peers: Vec<(String, Option<String>, Option<String>)>,
}

async fn mesh_view() -> MeshView {
    if let Ok(mesh_actor) = mesh::rpc_support::mesh_actor()
        && let Ok(st) = send(&mesh_actor, mesh::Status).await
    {
        let mut versions: HashMap<String, String> = HashMap::new();
        for s in &st.stats {
            if !s.version.is_empty() {
                versions.insert(s.id.0.clone(), s.version.clone());
            }
        }
        let peers = st
            .peers
            .into_iter()
            .map(|p| {
                let ver = p
                    .version
                    .filter(|v| !v.is_empty())
                    .or_else(|| versions.get(&p.id.0).cloned());
                (p.id.0, Some(p.name), ver)
            })
            .collect();
        return MeshView {
            self_id: st.self_id.0,
            self_name: st.self_name,
            peers,
        };
    }

    MeshView {
        self_id: String::new(),
        self_name: platform::process::hostname().to_owned(),
        peers: Vec::new(),
    }
}

/// Query THIS engine's local [`NodeUpdateStatus`] from `actor`.
pub async fn local_status(
    actor: &kameo::actor::ActorRef<UpdateActor>,
    self_id: String,
    self_name: String,
) -> Result<NodeUpdateStatus, String> {
    let snapshot = actor
        .ask(LocalStatusSnapshotReq)
        .await
        .map_err(|e| format!("update actor unavailable: {e}"))?;
    let mut status = snapshot.status;
    if let Some((installer, ctx)) = snapshot.check_ctx
        && let Ok(Ok(Some(candidate))) =
            tokio::time::timeout(Duration::from_secs(3), installer.check_latest(&ctx)).await
    {
        let _ = actor
            .ask(RecordLatest(Some(candidate.version.clone())))
            .await;
        if status.current_version.as_deref() != Some(candidate.version.as_str()) {
            status.latest_version = Some(candidate.version);
            if status.state == NodeUpdateState::UpToDate {
                status.state = NodeUpdateState::Available;
            }
        }
    }
    status.peer = self_id;
    status.name = Some(self_name);
    Ok(status)
}

/// Query a remote peer's update status over `transport` with a bounded `timeout`.
///
/// Tries `node_update_status { peer: null }` first, falling back to legacy
/// `update_status` if the peer answers `METHOD_NOT_FOUND`. Any connectivity
/// error, offline peer, or timeout returns `NodeUpdateState::Unreachable` —
/// never an RPC error.
pub async fn query_peer_status_via(
    ext: &Extensions,
    transport: Option<Arc<dyn Transport>>,
    peer_id: &str,
    peer_name: Option<String>,
    known_version: Option<String>,
    timeout: Duration,
) -> NodeUpdateStatus {
    if ext.get::<agent::rpc_forward::Forwarded>().is_some() {
        return NodeUpdateStatus::unreachable(
            peer_id,
            peer_name,
            known_version,
            "a forwarded call is never forwarded again",
        );
    }

    let peer_name_in = peer_name.clone();
    let known_version_in = known_version.clone();
    let fut = async move {
        let peer = PeerId(peer_id.to_owned());
        let first = agent::rpc_forward::to_peer_via::<NodeUpdateStatus>(
            ext,
            transport.clone(),
            &peer,
            "node_update_status",
            serde_json::json!([null]),
            timeout,
        )
        .await;

        match first {
            Ok(Some(mut status)) => {
                status.peer = peer_id.to_owned();
                if status.name.is_none() {
                    status.name = peer_name_in;
                }
                if status.current_version.is_none() {
                    status.current_version = known_version_in;
                }
                status
            }
            Ok(None) => NodeUpdateStatus::unreachable(
                peer_id,
                peer_name_in,
                known_version_in,
                "peer is offline",
            ),
            Err(e) if e.code() == jsonrpsee::types::error::METHOD_NOT_FOUND_CODE => {
                // Fallback for older engines that only implement `update_status`.
                match agent::rpc_forward::to_peer_via::<Option<UpdateReady>>(
                    ext,
                    transport,
                    &peer,
                    "update_status",
                    serde_json::json!([]),
                    timeout,
                )
                .await
                {
                    Ok(Some(Some(ready))) => NodeUpdateStatus {
                        peer: peer_id.to_owned(),
                        name: peer_name_in,
                        state: if ready.applied {
                            NodeUpdateState::Applied
                        } else {
                            NodeUpdateState::Available
                        },
                        current_version: known_version_in,
                        latest_version: Some(ready.version),
                        applied: ready.applied,
                        install_kind: None,
                        can_update: true,
                        reason: None,
                    },
                    Ok(Some(None)) => NodeUpdateStatus {
                        peer: peer_id.to_owned(),
                        name: peer_name_in,
                        state: NodeUpdateState::UpToDate,
                        current_version: known_version_in,
                        latest_version: None,
                        applied: false,
                        install_kind: None,
                        can_update: true,
                        reason: None,
                    },
                    Ok(None) => NodeUpdateStatus::unreachable(
                        peer_id,
                        peer_name_in,
                        known_version_in,
                        "peer is offline",
                    ),
                    Err(e2) => NodeUpdateStatus::unreachable(
                        peer_id,
                        peer_name_in,
                        known_version_in,
                        e2.message(),
                    ),
                }
            }
            Err(e) => NodeUpdateStatus::unreachable(
                peer_id,
                peer_name_in,
                known_version_in,
                e.message(),
            ),
        }
    };

    match tokio::time::timeout(timeout, fut).await {
        Ok(status) => status,
        Err(_) => NodeUpdateStatus::unreachable(
            peer_id,
            peer_name,
            known_version,
            format!("timed out after {}s", timeout.as_secs()),
        ),
    }
}

/// Entrypoint for `node_update_status { peer: Option<String> }`.
pub async fn node_update_status(
    actor: &kameo::actor::ActorRef<UpdateActor>,
    ext: &Extensions,
    peer: Option<String>,
) -> Result<NodeUpdateStatus, String> {
    let view = mesh_view().await;
    let target = peer.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let is_self = match target {
        None => true,
        Some(id) => !view.self_id.is_empty() && id == view.self_id,
    };
    if is_self {
        return local_status(actor, view.self_id, view.self_name).await;
    }

    let peer_id = target.expect("checked non-empty above");
    let (peer_name, known_ver) = view
        .peers
        .iter()
        .find(|(id, _, _)| id == peer_id)
        .map(|(_, name, ver)| (name.clone(), ver.clone()))
        .unwrap_or((None, None));
    let transport = agent::rpc_forward::transport().await;
    Ok(query_peer_status_via(
        ext,
        transport,
        peer_id,
        peer_name,
        known_ver,
        PEER_STATUS_TIMEOUT,
    )
    .await)
}

/// Entrypoint for `node_update_status_all`: this engine plus every known mesh
/// peer (queried concurrently with [`PEER_STATUS_TIMEOUT`]; unreachable peers
/// return `state: "unreachable"`, never an RPC error).
pub async fn node_update_status_all(
    actor: &kameo::actor::ActorRef<UpdateActor>,
    ext: &Extensions,
) -> Result<Vec<NodeUpdateStatus>, String> {
    let view = mesh_view().await;
    let self_row = local_status(actor, view.self_id, view.self_name).await?;
    let transport = agent::rpc_forward::transport().await;

    let peer_futs = view.peers.into_iter().map(|(id, name, ver)| {
        let t = transport.clone();
        async move { query_peer_status_via(ext, t, &id, name, ver, PEER_STATUS_TIMEOUT).await }
    });
    let mut rows = Vec::with_capacity(1 + peer_futs.len());
    rows.push(self_row);
    rows.extend(futures::future::join_all(peer_futs).await);
    Ok(rows)
}
