use crate as nodes;
use agent::rpc_forward as forward;
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::types::ErrorObjectOwned;
use link::rpc_support::{link, mint_as_holder};
use link::{CancelPair, Enable, LinkStatus, Pair, Pairing, Rename, RenameDevice, Revoke};
use mesh::rpc_support::mesh_actor;
use nodes::rpc_support::nodes;
use rpc_core::{Server, UNAUTHORIZED, failed, send};
use secrets::rpc_support::secrets;

#[rpc_core_macros::rpc_descriptors(owner = "nodes", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait NetworkApi {
    /// 184 §7.2: the mesh link id (`mesh/device_key`'s public id), minted only on the lease holder
    /// (`not the hub` elsewhere). Mesh-internal — accepted only over `theuth/rpc/1` (`Forwarded`).
    #[method(name = "link_mesh_id", with_extensions)]
    #[rpc_audience("mesh")]
    async fn link_mesh_id(&self) -> RpcResult<String>;
    /// Link state: relay, uplink, paired devices, pending pairing (31 §6.4).
    #[method(name = "link_status")]
    async fn link_status(&self) -> RpcResult<LinkStatus>;
    /// Turn the relay uplink on/off (persisted as `link.enabled`); `relay: Some` also rewrites `link.relay`.
    #[method(name = "link_enable")]
    async fn link_enable(&self, enabled: bool, relay: Option<String>) -> RpcResult<()>;
    /// Enable or disable push notification sending on this engine (persisted as `link.push`, 42 §5.4).
    #[method(name = "link_set_push")]
    async fn link_set_push(&self, enabled: bool) -> RpcResult<()>;
    /// Start (or restart) the single pending pairing: the QR string and its expiry.
    #[method(name = "link_pair")]
    async fn link_pair(&self) -> RpcResult<Pairing>;
    /// Drop the pending pairing.
    #[method(name = "link_cancel_pair")]
    async fn link_cancel_pair(&self) -> RpcResult<()>;
    /// Set the harness display name (persisted as `link.name`; empty → hostname).
    #[method(name = "link_rename")]
    async fn link_rename(&self, name: String) -> RpcResult<()>;
    /// Rename a paired device.
    #[method(name = "link_rename_device")]
    async fn link_rename_device(&self, id: String, name: String) -> RpcResult<()>;
    /// Revoke a paired device: close its conns, set `revoked_ms` (the row stays). A no-op on a
    /// revoked device.
    #[method(name = "link_revoke_device")]
    async fn link_revoke_device(&self, id: String) -> RpcResult<()>;
    /// Every row of the replicated device registry, revoked included (69 §3).
    #[method(name = "devices_list")]
    async fn devices_list(&self) -> RpcResult<Vec<link::DeviceInfo>>;
    /// Revoke a device (69 §3): `revoked_ms` set, conns closed; replicates to every hub. The row
    /// stays (listed as revoked, deleted 30 days later); a no-op on a revoked device.
    #[method(name = "device_revoke")]
    async fn device_revoke(&self, id: String) -> RpcResult<()>;
    /// Delete a device from the replicated registry (69 §3): revoked first when active (conns
    /// closed), then its row deleted on every node. A delete that loses to a concurrent write
    /// elsewhere leaves the row revoked, so the device cannot reconnect either way.
    #[method(name = "device_delete")]
    async fn device_delete(&self, id: String) -> RpcResult<()>;
    /// Rename a device in the replicated registry (69 §3).
    #[method(name = "device_rename")]
    async fn device_rename(&self, id: String, name: String) -> RpcResult<()>;
    /// Start a pairing against the MESH identity (69 decision 4): the QR
    /// string (4 parts, pending id last), its expiry and the pending id. Any
    /// engine may call it; the hub accepts the device. `name` is what the QR
    /// shows; `None` → the mesh's name.
    #[method(name = "device_pair_start")]
    async fn device_pair_start(&self, name: Option<String>) -> RpcResult<link::PairingPayload>;
    /// 224 §16.12: arm this engine's (ENGINE identity) pairing with a one-time link claim
    /// (`L1.…`, from a phone-made cloud node's user data via `t mesh devices claim`), turn Link on
    /// with the claim's relay and park this engine on the relay for the phone. Refused when the
    /// claim expired, lives longer than 30 minutes or was used here already.
    #[method(name = "device_pair_claim")]
    async fn device_pair_claim(&self, claim: String) -> RpcResult<link::ClaimAccepted>;
    /// Register or clear this paired device's push notification token (42 §5.4).
    /// Bound to the calling paired device's Noise static key; rejected for local, guest,
    /// internal, or forwarded callers.
    #[method(name = "device_push_register", with_extensions)]
    async fn device_push_register(
        &self,
        reg: Option<link::PushRegistration>,
    ) -> RpcResult<link::PushState>;
    /// Paired nodes with liveness and child counts (32 §6.6).
    #[method(name = "list_nodes")]
    async fn list_nodes(&self) -> RpcResult<Vec<nodes::Node>>;
    /// Pair with a node from its pasted key (31 §4.4 string); `name` overrides
    /// the node's own display name locally (32 §6.6).
    #[method(name = "add_node")]
    async fn add_node(&self, key: String, name: Option<String>) -> RpcResult<nodes::Node>;
    /// Close the node's conns, delete its row and best-effort revoke this
    /// harness on the node (32 §6.6).
    #[method(name = "remove_node")]
    async fn remove_node(&self, id: String) -> RpcResult<()>;
    /// Set a node's local alias (32 §6.6).
    #[method(name = "rename_node")]
    async fn rename_node(&self, id: String, name: String) -> RpcResult<()>;
    /// `link_pair` on the node over the control conn: a QR string a phone
    /// scans to pair with the node directly (32 §6.6, §8.2).
    #[method(name = "invite_node")]
    async fn invite_node(&self, id: String) -> RpcResult<Pairing>;
    /// This engine, its peers and the hub lease (67 §4, §12).
    #[method(name = "mesh_status")]
    async fn mesh_status(&self) -> RpcResult<mesh::MeshStatus>;
    /// A pairing string another engine can `t mesh add` (67 §4.1).
    #[method(name = "mesh_pairing_string")]
    async fn mesh_pairing_string(&self) -> RpcResult<String>;
    /// Pair with the engine behind `pairing`; mutual and transitive (67 §4.1).
    #[method(name = "mesh_add")]
    async fn mesh_add(&self, pairing: String) -> RpcResult<mesh::Peer>;
    /// This engine's hub lease preference (67 §4.5); written to `mesh.hub`.
    #[method(name = "mesh_set_hub")]
    async fn mesh_set_hub(&self, pref: mesh::HubPref) -> RpcResult<mesh::LeaseState>;
    /// Rename the mesh itself (replicated `mesh_meta["name"]`, mesh-wide).
    #[method(name = "mesh_set_name")]
    async fn mesh_set_name(&self, name: String) -> RpcResult<String>;
    /// Override this engine's machine class (`null` = auto); written to local config `mesh.class`.
    #[method(name = "mesh_set_class")]
    async fn mesh_set_class(
        &self,
        class: Option<mesh::EngineClass>,
    ) -> RpcResult<mesh::EngineClass>;
    /// Make `id` (this engine or a reachable peer) the hub immediately.
    #[method(name = "mesh_force_hub", with_extensions)]
    async fn mesh_force_hub(&self, id: mesh::EngineId) -> RpcResult<mesh::LeaseState>;
    /// 183 §6.8: engines the Nearby browse sees, not paired; empty while no window is open.
    #[method(name = "mesh_nearby")]
    async fn mesh_nearby(&self) -> RpcResult<Vec<mesh::NearbyEngine>>;
    /// 183 §6.8: open (`true`, Settings › Network shown) or close the Nearby window. `true` is a
    /// 30 s lease: the open page re-sends it every 10 s and on reconnect.
    #[method(name = "mesh_nearby_watch")]
    async fn mesh_nearby_watch(&self, open: bool) -> RpcResult<()>;
    /// 183 §6.8: start a code-checked pairing with Nearby engine `id`.
    #[method(name = "mesh_pair_nearby")]
    async fn mesh_pair_nearby(&self, id: String) -> RpcResult<mesh::PairCeremony>;
    /// 183 §6.8: this side's Pair (`accept`) or Cancel for a ceremony.
    #[method(name = "mesh_pair_answer")]
    async fn mesh_pair_answer(&self, ceremony: uuid::Uuid, accept: bool) -> RpcResult<()>;
    /// 183 §6.2 (W-14): agents on this engine and `id` may message each other (`on`), or
    /// not; written to `mesh.messaging_off`.
    #[method(name = "mesh_set_messaging")]
    async fn mesh_set_messaging(&self, id: String, on: bool) -> RpcResult<()>;
    /// 183 R1 (S1): keep (`keep`: pair it again) or drop a machine an unpaired machine
    /// introduced (`MeshStatus.quarantined`).
    #[method(name = "mesh_confirm_peer")]
    async fn mesh_confirm_peer(&self, id: String, keep: bool) -> RpcResult<()>;
    /// 183 §6.7: "Let nearby machines find this one while pairing"; written to `mesh.nearby`.
    #[method(name = "mesh_set_nearby")]
    async fn mesh_set_nearby(&self, on: bool) -> RpcResult<()>;
    /// 183 §6.7: rename a machine: `mesh.name` for this engine, `peers.name` otherwise.
    #[method(name = "mesh_rename")]
    async fn mesh_rename(&self, id: String, name: String) -> RpcResult<()>;
    /// 183 §6.9: the newest vault-key rotation; `null` before the first.
    #[method(name = "vault_rotation")]
    async fn vault_rotation(&self) -> RpcResult<Option<secrets::RotationState>>;
    /// 183 §6.9.12: rotate the vault key without an unpair, or retry a failed rotation.
    #[method(name = "vault_rotate")]
    async fn vault_rotate(&self) -> RpcResult<secrets::RotationState>;
}

#[async_trait]
impl NetworkApiServer for Server {
    async fn link_mesh_id(&self, ext: &Extensions) -> RpcResult<String> {
        if ext.get::<forward::Forwarded>().is_none() {
            return Err(ErrorObjectOwned::owned(
                UNAUTHORIZED,
                "link_mesh_id is mesh-internal",
                None::<()>,
            ));
        }
        // W-v: only the lease holder mints `mesh/device_key`; `not the hub` elsewhere.
        let vault = secrets::handle(&self.rt)
            .await
            .ok_or_else(|| failed("secrets vault unavailable"))?;
        mint_as_holder(&vault).await.map_err(failed)
    }

    async fn link_status(&self) -> RpcResult<LinkStatus> {
        send(&link()?, link::Status).await
    }

    async fn link_enable(&self, enabled: bool, relay: Option<String>) -> RpcResult<()> {
        send(&link()?, Enable { enabled, relay }).await
    }

    async fn link_set_push(&self, enabled: bool) -> RpcResult<()> {
        send(&link()?, link::SetPushEnabled { enabled }).await
    }

    async fn link_pair(&self) -> RpcResult<Pairing> {
        send(&link()?, Pair).await
    }

    async fn link_cancel_pair(&self) -> RpcResult<()> {
        send(&link()?, CancelPair).await
    }

    async fn link_rename(&self, name: String) -> RpcResult<()> {
        send(&link()?, Rename { name }).await
    }

    async fn link_rename_device(&self, id: String, name: String) -> RpcResult<()> {
        send(&link()?, RenameDevice { id, name }).await
    }

    async fn link_revoke_device(&self, id: String) -> RpcResult<()> {
        send(&link()?, Revoke { id }).await
    }

    async fn devices_list(&self) -> RpcResult<Vec<link::DeviceInfo>> {
        send(&link()?, link::DevicesList).await
    }

    async fn device_revoke(&self, id: String) -> RpcResult<()> {
        send(&link()?, Revoke { id }).await
    }

    async fn device_delete(&self, id: String) -> RpcResult<()> {
        send(&link()?, link::DeleteDevice { id }).await
    }

    async fn device_rename(&self, id: String, name: String) -> RpcResult<()> {
        send(&link()?, RenameDevice { id, name }).await
    }

    async fn device_pair_start(&self, name: Option<String>) -> RpcResult<link::PairingPayload> {
        send(&link()?, link::DevicePairStart { name }).await
    }

    async fn device_pair_claim(&self, claim: String) -> RpcResult<link::ClaimAccepted> {
        send(&link()?, link::ClaimPairing { claim }).await
    }

    async fn device_push_register(
        &self,
        ext: &Extensions,
        reg: Option<link::PushRegistration>,
    ) -> RpcResult<link::PushState> {
        if ext.get::<forward::Forwarded>().is_some() {
            return Err(ErrorObjectOwned::owned(
                UNAUTHORIZED,
                "device_push_register requires a paired device session",
                None::<()>,
            ));
        }
        let peer = ext.get::<rpc_core::RpcPeer>();
        let Some(device) = peer.and_then(|p| {
            (!p.is_internal() && p.guest().is_none())
                .then(|| p.device())
                .flatten()
        }) else {
            return Err(ErrorObjectOwned::owned(
                UNAUTHORIZED,
                "device_push_register requires a paired device session",
                None::<()>,
            ));
        };
        let actor = link()?;
        actor
            .ask(link::SetPush { key: device, reg })
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(err) => {
                    ErrorObjectOwned::owned(err.code, err.message, None::<()>)
                }
                other => {
                    ErrorObjectOwned::owned(rpc_core::ASK_FAILED, other.to_string(), None::<()>)
                }
            })
    }

    async fn list_nodes(&self) -> RpcResult<Vec<nodes::Node>> {
        send(&nodes()?, nodes::Status).await
    }

    async fn add_node(&self, key: String, name: Option<String>) -> RpcResult<nodes::Node> {
        send(&nodes()?, nodes::Add { key, name }).await
    }

    async fn remove_node(&self, id: String) -> RpcResult<()> {
        send(&nodes()?, nodes::Remove { id }).await
    }

    async fn rename_node(&self, id: String, name: String) -> RpcResult<()> {
        send(&nodes()?, nodes::Rename { id, name }).await
    }

    async fn invite_node(&self, id: String) -> RpcResult<Pairing> {
        send(&nodes()?, nodes::Invite { id }).await
    }

    // 67: every method is one `ask`; the actors answer `not built` until
    // their workers fill them (docs/design/67-contract.md).

    async fn mesh_status(&self) -> RpcResult<mesh::MeshStatus> {
        send(&mesh_actor()?, mesh::Status).await
    }

    async fn mesh_pairing_string(&self) -> RpcResult<String> {
        send(&mesh_actor()?, mesh::PairingString).await
    }

    async fn mesh_add(&self, pairing: String) -> RpcResult<mesh::Peer> {
        send(&mesh_actor()?, mesh::AddPeer(pairing)).await
    }

    async fn mesh_set_hub(&self, pref: mesh::HubPref) -> RpcResult<mesh::LeaseState> {
        send(&mesh_actor()?, mesh::SetHubPref(pref)).await
    }

    async fn mesh_set_name(&self, name: String) -> RpcResult<String> {
        send(&mesh_actor()?, mesh::SetMeshName(name)).await
    }

    async fn mesh_set_class(
        &self,
        class: Option<mesh::EngineClass>,
    ) -> RpcResult<mesh::EngineClass> {
        send(&mesh_actor()?, mesh::SetClass(class)).await
    }

    async fn mesh_force_hub(
        &self,
        ext: &Extensions,
        id: mesh::EngineId,
    ) -> RpcResult<mesh::LeaseState> {
        let actor = mesh_actor()?;
        let status = send(&actor, mesh::Status).await?;
        let is_self = id == status.self_id;
        let target_peer = if is_self {
            None
        } else {
            let peer = status
                .peers
                .iter()
                .find(|p| p.id == id)
                .ok_or_else(|| failed(format!("unknown machine {id}")))?;
            if !peer.reachable {
                return Err(failed(format!("machine {id} is offline")));
            }
            Some(peer)
        };

        // 1. Promote target to `prefer` (locally or via forwarded `mesh_set_hub`).
        if is_self {
            if status.self_hub_pref != mesh::HubPref::Prefer {
                send(&actor, mesh::SetHubPref(mesh::HubPref::Prefer)).await?;
            }
        } else if let Some(peer) = target_peer
            && peer.hub_pref != mesh::HubPref::Prefer
        {
            let res = forward::to_peer::<serde_json::Value>(
                ext,
                &mesh::PeerId(id.0.clone()),
                "mesh_set_hub",
                serde_json::json!({ "pref": mesh::HubPref::Prefer }),
            )
            .await?;
            if res.is_none() {
                return Err(failed(format!("machine {id} is offline")));
            }
        }

        // 2. Demote other reachable `prefer` nodes to `eligible`.
        if !is_self && status.self_hub_pref == mesh::HubPref::Prefer {
            send(&actor, mesh::SetHubPref(mesh::HubPref::Eligible)).await?;
        }
        for peer in &status.peers {
            if peer.id != id
                && peer.reachable
                && peer.hub_pref == mesh::HubPref::Prefer
                && let Err(e) = forward::to_peer::<serde_json::Value>(
                    ext,
                    &mesh::PeerId(peer.id.0.clone()),
                    "mesh_set_hub",
                    serde_json::json!({ "pref": mesh::HubPref::Eligible }),
                )
                .await
            {
                tracing::warn!(
                    peer = %peer.id,
                    "mesh_force_hub: demote prefer peer failed: {e}"
                );
            }
        }

        // 3. Write replicated `mesh_meta["hub_force"]`, gossip `ForceHub`, and recompute lease.
        send(&actor, mesh::ForceHub(id)).await
    }

    // 183 Phase 2 (§10.1): one `ask` each; the mesh answers "not built yet" where
    // the Nearby and rotation workers have not landed.

    async fn mesh_nearby(&self) -> RpcResult<Vec<mesh::NearbyEngine>> {
        send(&mesh_actor()?, mesh::Nearby).await
    }

    async fn mesh_nearby_watch(&self, open: bool) -> RpcResult<()> {
        send(&mesh_actor()?, mesh::NearbyWatch(open)).await
    }

    async fn mesh_pair_nearby(&self, id: String) -> RpcResult<mesh::PairCeremony> {
        send(&mesh_actor()?, mesh::PairNearby(mesh::EngineId(id))).await
    }

    async fn mesh_pair_answer(&self, ceremony: uuid::Uuid, accept: bool) -> RpcResult<()> {
        send(&mesh_actor()?, mesh::PairAnswer { ceremony, accept }).await
    }

    async fn mesh_confirm_peer(&self, id: String, keep: bool) -> RpcResult<()> {
        send(
            &mesh_actor()?,
            mesh::ConfirmPeer {
                id: mesh::EngineId(id),
                keep,
            },
        )
        .await
    }

    async fn mesh_set_messaging(&self, id: String, on: bool) -> RpcResult<()> {
        send(
            &mesh_actor()?,
            mesh::SetMessaging {
                id: mesh::EngineId(id),
                on,
            },
        )
        .await
    }

    async fn mesh_set_nearby(&self, on: bool) -> RpcResult<()> {
        send(&mesh_actor()?, mesh::SetNearby(on)).await
    }

    async fn mesh_rename(&self, id: String, name: String) -> RpcResult<()> {
        send(
            &mesh_actor()?,
            mesh::Rename {
                id: mesh::EngineId(id),
                name,
            },
        )
        .await
    }

    async fn vault_rotation(&self) -> RpcResult<Option<secrets::RotationState>> {
        send(&secrets()?, secrets::GetRotation).await
    }

    async fn vault_rotate(&self) -> RpcResult<secrets::RotationState> {
        send(&mesh_actor()?, mesh::RotateVault).await
    }
}

/// Build this domain's RPC module.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(NetworkApiServer::into_rpc(server), rpc_descriptors())
        .expect("nodes RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn device_push_register_rejects_non_device_peers() {
        let dir =
            std::env::temp_dir().join(format!("theuth-nodes-rpc-test-{}", rand::random::<u64>()));
        let rt = runtime::Runtime::new(Default::default(), dir);
        let server = rpc_core::Server::new(rt);

        // 1. No peer at all.
        let err = server
            .device_push_register(&Extensions::new(), None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), UNAUTHORIZED);

        // 2. Local peer.
        let mut ext = Extensions::new();
        let (local, _g1) = rpc_core::RpcPeer::open();
        ext.insert(local);
        assert_eq!(
            server
                .device_push_register(&ext, None)
                .await
                .unwrap_err()
                .code(),
            UNAUTHORIZED
        );

        // 3. Unbound remote peer.
        let mut ext = Extensions::new();
        let (remote, _g2) = rpc_core::RpcPeer::open_remote();
        ext.insert(remote);
        assert_eq!(
            server
                .device_push_register(&ext, None)
                .await
                .unwrap_err()
                .code(),
            UNAUTHORIZED
        );

        // 4. Guest peer.
        let mut ext = Extensions::new();
        let (guest, _g3) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
        ext.insert(guest);
        assert_eq!(
            server
                .device_push_register(&ext, None)
                .await
                .unwrap_err()
                .code(),
            UNAUTHORIZED
        );

        // 5. Internal peer.
        let mut ext = Extensions::new();
        ext.insert(rpc_core::RpcPeer::internal());
        assert_eq!(
            server
                .device_push_register(&ext, None)
                .await
                .unwrap_err()
                .code(),
            UNAUTHORIZED
        );

        // 6. Forwarded peer (even if paired device peer somehow present).
        let mut ext = Extensions::new();
        let (dev, _g4) = rpc_core::RpcPeer::open_remote_device([7; 32]);
        ext.insert(dev);
        ext.insert(forward::Forwarded(mesh::PeerId("peer-1".into())));
        assert_eq!(
            server
                .device_push_register(&ext, None)
                .await
                .unwrap_err()
                .code(),
            UNAUTHORIZED
        );
    }
}
