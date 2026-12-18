//! Link plugin: pair phones/browsers to this harness through a stateless
//! relay and serve them the RPC API over Noise (design doc 31).
//!
//! Public surface consumed by other plugins:
//! - commands on the [`LINK_ACTOR`] actor ([`LinkActor`]): [`Status`],
//!   [`Enable`], [`Pair`], [`CancelPair`], [`Rename`], [`RenameDevice`],
//!   [`Revoke`]
//! - events: [`LinkEvent`]
//! - [`rpc_core::RpcPeer`]: the authenticated connection behind an RPC call (mode-0
//!   conns here, local sockets in `rpc`), read from jsonrpsee extensions
//! - [`qr`] renders a pairing string for terminals
//!
//! Modules: [`identity`] (static key, prologue), [`store`] (`link.sqlite`:
//! the replicated `devices`/`pending` tables, 69), [`devices`] (their
//! in-memory mirrors), [`pairing`] (the §4.4 string), [`uplink`] (relay
//! socket, `NK`, demux), [`mesh_uplink`] (the mesh identity's second uplink,
//! hub duty, 69 §2), [`follow`] (the lease and the tables it follows),
//! [`conn`] (per-conn `IK`/`IKpsk2` handshake and records, dispatched by
//! mode — 32 §4.2), [`initiator`] (this harness as a device of another, 32
//! §4.1), [`state`] (what those share).
//!
//! What a conn dispatches into arrives by message: `rpc` `tell`s
//! [`SetDispatch`] once at start (32 §13).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use kameo::actor::{ActorRef, Spawn};
use kameo::message::{Context, Message};
use runtime::Runtime;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Hub RPC methods and typed clients.
pub mod rpc_hub;

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([rpc_hub::rpc_module(server)]).expect("link RPC composition")
}

pub mod claim;
pub mod conn;
pub mod devices;
pub mod follow;
pub mod identity;
pub mod initiator;
pub mod mesh_uplink;
pub mod pairing;
pub mod push;
pub mod rpc_sharing;
/// Provider-owned helpers used by RPC method owners.
pub mod rpc_support;
pub mod state;
pub mod store;
pub mod types;
pub mod uplink;
pub mod widgets;

pub use claim::ClaimPairing;
pub use conn::RecordChannel;
pub use devices::{PushReg, WidgetPushReg};
pub use types::*;

use devices::Devices;
use identity::Identity;
use pairing::Pending;
use state::{Ctx, State};

/// The plugin.
pub struct LinkPlugin;

/// Declare wire contracts before starting producers, including disabled services.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<LinkEvent>().await
}

/// Render `text` as a unicode half-block QR code without quiet zone (`EcLevel::L` for v2 density).
pub fn qr(text: &str) -> String {
    match qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::L) {
        Ok(code) => code
            .render::<qrcode::render::unicode::Dense1x2>()
            .quiet_zone(false)
            .build(),
        Err(e) => format!("(qr unavailable: {e})"),
    }
}

/// The [`LINK_ACTOR`] actor: config, identity, devices, the pending pairing,
/// the uplink task's lifetime and — as the hub — the mesh uplink's (69 §2).
#[derive(kameo::Actor)]
pub struct LinkActor {
    ctx: Arc<Ctx>,
    config_path: PathBuf,
    uplink: Option<CancellationToken>,
    pair_timer: Option<JoinHandle<()>>,
    /// Where this engine stands with the hub lease (`follow`).
    follower: mesh::lease::Follower,
    /// The mesh identity's uplink while this engine is the hub.
    mesh: Option<mesh_uplink::MeshUplink>,
    /// A `mesh/device_key` load is in flight.
    mesh_loading: bool,
    /// The mesh answered `Status` (or is absent): the reconcile may start the mesh uplink. Until
    /// then `follower.holding` is only its default and must not register anything.
    mesh_ready: bool,
    /// Alert episode ids already pushed (or seeded) on this run (42 §5.6).
    pushed: HashSet<String>,
    /// `false` until the first `Alerts` after boot or hub lease gain seeds `pushed` (42 §5.6).
    push_seeded: bool,
    /// Per-device 30/h push rate cap (42 §5.6).
    push_buckets: push::PushRateLimiter,
    /// Per-device Apple WidgetKit push budget and trailing-edge coalescer (T-822).
    widget_push_budget: widgets::WidgetPushBudget,
}

/// Terminal-mode answer when the uplink is off.
const DISABLED: &str = "link is disabled";

/// YAML value for a string key: double-quoted (a JSON string is one).
fn yaml_str(s: &str) -> String {
    serde_json::to_string(s).expect("a str serialises to JSON")
}

impl LinkActor {
    fn write(&self, key: &str, value: &str) -> Result<(), String> {
        runtime::write_config_value(&self.config_path, "link", key, value)
            .map_err(|e| format!("write {}: {e}", self.config_path.display()))
    }

    /// Load or create the identity into the state; no-op when present.
    fn ensure_identity(&self) -> Result<(), String> {
        let mut st = self.ctx.lock();
        if st.identity.is_none() {
            let id = Identity::load_or_create(&self.ctx.rt.data_dir.join("link"))
                .map_err(|e| format!("link identity: {e:#}"))?;
            st.identity = Some(id);
        }
        Ok(())
    }

    fn start_uplink(&mut self) {
        self.stop_uplink();
        let token = CancellationToken::new();
        tokio::spawn(uplink::supervise(self.ctx.clone(), token.clone()));
        self.uplink = Some(token);
    }

    fn stop_uplink(&mut self) {
        if let Some(t) = self.uplink.take() {
            t.cancel();
        }
    }

    /// Drop the pending pairing; `true` when there was one.
    fn clear_pairing(&mut self) -> bool {
        if let Some(t) = self.pair_timer.take() {
            t.abort();
        }
        self.ctx.lock().pairing.take().is_some()
    }

    async fn publish_pairing_ended(&self) {
        self.ctx
            .rt
            .publish(LinkEvent::LinkPairing {
                key: None,
                expires_at_ms: None,
            })
            .await;
    }

    /// The mesh identity (69 decision 1) for a pairing: the vault's
    /// `mesh/device_key`, minted here when no engine of the mesh has one yet;
    /// cached in the state afterwards.
    async fn mesh_identity(&self) -> Result<Identity, String> {
        load_mesh_identity(&self.ctx).await
    }
}

/// [`LinkActor::mesh_identity`]: `mesh/device_key`, `mesh/device_mlkem_key`, and
/// `mesh/device_mldsa_key`, minted if absent.
pub(crate) async fn load_mesh_identity(ctx: &Ctx) -> Result<Identity, String> {
    if let Some(id) = ctx.lock().mesh_identity.clone()
        && id.mlkem.is_some()
        && id.mldsa.is_some()
    {
        return Ok(id);
    }
    let key = secrets::mesh_device_key(&ctx.rt)
        .await
        .map_err(|e| format!("mesh device key: {e:#}"))?;
    let mlkem = secrets::mesh_device_mlkem_key(&ctx.rt)
        .await
        .map_err(|e| format!("mesh device mlkem key: {e:#}"))?;
    let mldsa = secrets::mesh_device_mldsa_key(&ctx.rt)
        .await
        .map_err(|e| format!("mesh device mldsa key: {e:#}"))?;
    Ok(cache_mesh_identity(
        ctx,
        Identity::from_private_and_pq(*key, &mlkem, &mldsa),
    ))
}

/// The mesh identity when the mesh has one — never minted (`follow`: a hub *serves* the mesh
/// identity; only a pairing creates it, so two engines that ran alone before pairing do not each
/// mint a key and collide, which would strand every device on the loser at the first failover).
pub(crate) async fn existing_mesh_identity(ctx: &Ctx) -> Result<Option<Identity>, String> {
    if let Some(id) = ctx.lock().mesh_identity.clone() {
        return Ok(Some(id));
    }
    let key = secrets::mesh_device_key_existing(&ctx.rt)
        .await
        .map_err(|e| format!("mesh device key: {e:#}"))?;
    let Some(k) = key else {
        return Ok(None);
    };
    let mlkem = secrets::mesh_device_mlkem_key_existing(&ctx.rt)
        .await
        .map_err(|e| format!("mesh device mlkem key: {e:#}"))?;
    let mldsa = secrets::mesh_device_mldsa_key_existing(&ctx.rt)
        .await
        .map_err(|e| format!("mesh device mldsa key: {e:#}"))?;
    Ok(Some(cache_mesh_identity(
        ctx,
        Identity::from_private_with_opt_pq(*k, mlkem.as_deref(), mldsa.as_deref()),
    )))
}

fn cache_mesh_identity(ctx: &Ctx, mut id: Identity) -> Identity {
    let mut st = ctx.lock();
    if let Some(existing) = st.mesh_identity.as_ref()
        && existing.private == id.private
    {
        if existing.mlkem.is_some() && id.mlkem.is_none() {
            id.mlkem = existing.mlkem.clone();
        }
        if existing.mldsa.is_some() && id.mldsa.is_none() {
            id.mldsa = existing.mldsa.clone();
        }
    }
    st.mesh_identity = Some(id.clone());
    st.mesh.get_or_insert(MeshLink {
        device_id: id.id.clone(),
        connected: false,
    });
    id
}

/// 184 §7.2 (W-v): the mesh link id, read only: the public id of `vault`'s `mesh/device_key` when
/// the mesh has one, `None` otherwise. Never mints; the private key is dropped on return and
/// nothing is cached (so `LinkStatus.mesh` stays unset on a Link-off engine).
pub fn mesh_link_id(vault: &secrets::Vault) -> Result<Option<String>, String> {
    let key = vault
        .mesh_device_key_if_set()
        .map_err(|e| format!("mesh device key: {e:#}"))?;
    Ok(key.map(|k| identity::b64(&identity::public_of(&k))))
}

/// 184 §7.2 (W-v): `link_mesh_id` on the lease holder, the only engine that may mint
/// `mesh/device_key` (a second minter's row would lose the LWW and kill its links): the mesh link
/// id, minted when the mesh has none yet. The holder's follow loop then loads the row and
/// registers the mesh uplink (`SecretsEvent::Changed`). `holder: false` refuses before the vault
/// is touched.
pub async fn mint_mesh_link_id(vault: &secrets::Vault, holder: bool) -> Result<String, String> {
    if !holder {
        return Err("not the hub".into());
    }
    let key = vault
        .mesh_device_key()
        .await
        .map_err(|e| format!("mesh device key: {e:#}"))?;
    let _ = vault
        .mesh_device_mlkem_key()
        .await
        .map_err(|e| format!("mesh device mlkem key: {e:#}"))?;
    let _ = vault
        .mesh_device_mldsa_key()
        .await
        .map_err(|e| format!("mesh device mldsa key: {e:#}"))?;
    Ok(identity::b64(&identity::public_of(&key)))
}

impl Message<Status> for LinkActor {
    type Reply = LinkStatus;

    async fn handle(&mut self, _: Status, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ctx.lock().status()
    }
}

impl Message<MeshLinkId> for LinkActor {
    type Reply = Result<String, String>;

    async fn handle(&mut self, _: MeshLinkId, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if let Some(id) = self.ctx.lock().mesh_identity.as_ref() {
            return Ok(id.id.clone());
        }
        let vault = secrets::handle(&self.ctx.rt)
            .await
            .ok_or_else(|| "secrets vault unavailable".to_owned())?;
        mesh_link_id(&vault)?.ok_or_else(|| "the mesh has no link id yet".to_owned())
    }
}

impl Message<SetDispatch> for LinkActor {
    type Reply = ();

    async fn handle(&mut self, m: SetDispatch, _: &mut Context<Self, Self::Reply>) {
        self.ctx.set_dispatch(m);
    }
}

impl Message<Enable> for LinkActor {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Enable, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let relay_changed = m.relay.is_some();
        if let Some(relay) = &m.relay {
            if !(relay.starts_with("wss://") || relay.starts_with("ws://")) {
                return Err("relay must start with ws:// or wss://".into());
            }
            self.write("relay", &yaml_str(relay))?;
        }
        self.write("enabled", if m.enabled { "true" } else { "false" })?;
        {
            let mut st = self.ctx.lock();
            if let Some(relay) = m.relay {
                st.cfg.relay = relay;
            }
            st.cfg.enabled = m.enabled;
        }
        if m.enabled {
            self.ensure_identity()?;
            if self.uplink.is_none() || relay_changed {
                self.start_uplink();
            }
        } else {
            self.stop_uplink();
            if self.clear_pairing() {
                self.publish_pairing_ended().await;
            }
        }
        // The mesh uplink follows `enabled` and the relay too (69 §8: `link.relay` applies to both).
        if relay_changed && let Some(up) = self.mesh.take() {
            up.stop();
        }
        self.sync_mesh(ctx.actor_ref().clone()).await;
        Ok(())
    }
}

impl Message<Pair> for LinkActor {
    type Reply = Result<Pairing, String>;

    async fn handle(&mut self, _: Pair, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let pending = {
            let mut st = self.ctx.lock();
            let Some(identity) = st.identity.as_ref().filter(|_| st.cfg.enabled) else {
                return Err(DISABLED.into());
            };
            if st.devices.len() >= st.cfg.max_devices {
                return Err(format!(
                    "max_devices ({}) reached; revoke one first",
                    st.cfg.max_devices
                ));
            }
            let p = Pending::new_for(&st.cfg.relay, identity, st.name());
            st.pairing = Some(p.clone());
            p
        };
        if let Some(t) = self.pair_timer.take() {
            t.abort();
        }
        let me = ctx.actor_ref().clone();
        let secret = pending.secret;
        let ttl = std::time::Duration::from_millis(pairing::TTL_MS);
        self.pair_timer = Some(tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            let _ = me.tell(Expire(secret)).await;
        }));
        self.ctx
            .rt
            .publish(LinkEvent::LinkPairing {
                key: Some(pending.key.clone()),
                expires_at_ms: Some(pending.expires_at_ms),
            })
            .await;
        Ok(pending.pairing())
    }
}

/// Internal: the pairing with this secret timed out.
struct Expire([u8; 32]);

impl Message<Expire> for LinkActor {
    type Reply = ();

    async fn handle(&mut self, m: Expire, _: &mut Context<Self, Self::Reply>) {
        let ended = {
            let mut st = self.ctx.lock();
            let same = st.pairing.as_ref().is_some_and(|p| p.secret == m.0);
            same && st.pairing.take().is_some()
        };
        if ended {
            self.pair_timer = None;
            self.publish_pairing_ended().await;
        }
    }
}

impl Message<CancelPair> for LinkActor {
    type Reply = ();

    async fn handle(&mut self, _: CancelPair, _: &mut Context<Self, Self::Reply>) {
        if self.clear_pairing() {
            self.publish_pairing_ended().await;
        }
    }
}

impl Message<Rename> for LinkActor {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Rename, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.write("name", &yaml_str(&m.name))?;
        self.ctx.lock().cfg.name = m.name;
        Ok(())
    }
}

impl Message<RenameDevice> for LinkActor {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: RenameDevice, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if !self.ctx.lock().devices.rename(&m.id, &m.name) {
            return Err(format!("unknown device {}", m.id));
        }
        self.ctx.rt.publish(LinkEvent::DevicesChanged).await;
        Ok(())
    }
}

impl Message<Revoke> for LinkActor {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Revoke, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        {
            let mut st = self.ctx.lock();
            let row = st
                .devices
                .any_by_id(&m.id)
                .ok_or_else(|| format!("unknown device {}", m.id))?;
            let key = row.key;
            let active = row.active();
            // Always cancel any conn for this key (established or in the pre-DeviceAuth window),
            // even when the row is already inactive (repeated revoke).
            for c in st.all_conns().filter(|c| c.matches_key(&key)) {
                c.cancel.cancel();
            }
            if !active {
                return Ok(());
            }
            st.devices.remove(&m.id);
            self.push_buckets.remove(&m.id);
            self.widget_push_budget.remove(&m.id);
        }
        self.ctx
            .rt
            .publish(LinkEvent::LinkRevoked { id: m.id })
            .await;
        self.ctx.rt.publish(LinkEvent::DevicesChanged).await;
        Ok(())
    }
}

impl Message<DeleteDevice> for LinkActor {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: DeleteDevice, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let was_active = {
            let mut st = self.ctx.lock();
            let key = st
                .devices
                .any_by_id(&m.id)
                .map(|r| r.key)
                .ok_or_else(|| format!("unknown device {}", m.id))?;
            for c in st.all_conns().filter(|c| c.matches_key(&key)) {
                c.cancel.cancel();
            }
            st.devices.delete(&m.id).is_some_and(|r| r.active())
        };
        self.push_buckets.remove(&m.id);
        self.widget_push_budget.remove(&m.id);
        if was_active {
            self.ctx
                .rt
                .publish(LinkEvent::LinkRevoked { id: m.id })
                .await;
        }
        self.ctx.rt.publish(LinkEvent::DevicesChanged).await;
        Ok(())
    }
}
impl LinkActor {
    /// Spawn a standalone `LinkActor` connected to `relay_url` for cross-crate integration tests
    /// (without registering the global `LINK_ACTOR` name so parallel tests remain isolated).
    #[doc(hidden)]
    pub fn spawn_for_widget_test(
        rt: Runtime,
        relay_url: String,
        engine: Identity,
        paired_devices: Vec<devices::Row>,
        widget_push_budget: widgets::WidgetPushBudget,
    ) -> ActorRef<LinkActor> {
        let mut devices = Devices::empty();
        for row in paired_devices {
            devices.insert(row);
        }
        let state = State {
            cfg: LinkConfig {
                enabled: true,
                relay: relay_url,
                push: true,
                ..LinkConfig::default()
            },
            hostname: "test-host".to_owned(),
            identity: Some(engine),
            devices,
            pairing: None,
            pending: devices::Pending::new(None, None),
            mesh_identity: None,
            mesh: None,
            connected: false,
            conns: Default::default(),
            mesh_conns: Default::default(),
            uplink: None,
            mesh_uplink: None,
            mesh_uplink_gen: 0,
            guests: Default::default(),
        };
        let ctx = Ctx::new(rt.clone(), state);
        let mut actor = LinkActor {
            ctx: ctx.clone(),
            config_path: rt.data_dir.join("config.yaml"),
            uplink: None,
            pair_timer: None,
            follower: mesh::lease::Follower::default(),
            mesh: None,
            mesh_loading: false,
            mesh_ready: true,
            pushed: HashSet::new(),
            push_seeded: false,
            push_buckets: push::PushRateLimiter::default(),
            widget_push_budget,
        };
        actor.start_uplink();
        let actor_ref = LinkActor::spawn(actor);
        ctx.set_actor(actor_ref.clone());
        actor_ref
    }

    /// D11: revoke every active device (rows stay, conns close); the count revoked. Used by
    /// [`ResetDevices`] and by an engine that sees `mesh/device_key` change (183 R1).
    pub(crate) async fn revoke_all_devices(&mut self) -> u32 {
        let ids: Vec<String> = {
            let mut st = self.ctx.lock();
            // Cancel conns (established or pre-DeviceAuth) for every known device, active or already inactive.
            let all_keys: Vec<[u8; 32]> = st.devices.all().iter().map(|r| r.key).collect();
            for key in &all_keys {
                for c in st.all_conns().filter(|c| c.matches_key(key)) {
                    c.cancel.cancel();
                }
            }
            let active_ids: Vec<String> = st.devices.rows().map(|r| r.id.clone()).collect();
            for id in &active_ids {
                st.devices.remove(id);
                self.push_buckets.remove(id);
                self.widget_push_budget.remove(id);
            }
            active_ids
        };
        for id in &ids {
            self.ctx
                .rt
                .publish(LinkEvent::LinkRevoked { id: id.clone() })
                .await;
        }
        self.ctx.rt.publish(LinkEvent::DevicesChanged).await;
        u32::try_from(ids.len()).unwrap_or(u32::MAX)
    }
}

impl Message<ResetDevices> for LinkActor {
    type Reply = Result<u32, String>;

    async fn handle(
        &mut self,
        _: ResetDevices,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let n = self.revoke_all_devices().await;
        self.drop_mesh_identity(ctx.actor_ref().clone()).await;
        Ok(n)
    }
}

impl Message<DevicesList> for LinkActor {
    type Reply = Vec<DeviceInfo>;

    async fn handle(&mut self, _: DevicesList, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ctx
            .lock()
            .devices
            .all()
            .iter()
            .map(devices::Row::info)
            .collect()
    }
}

impl Message<DevicePairStart> for LinkActor {
    type Reply = Result<PairingPayload, String>;

    async fn handle(
        &mut self,
        m: DevicePairStart,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let identity = self.mesh_identity().await?;
        // A pairing may have just minted the mesh identity: a hub registers it now, not at the
        // next vault change.
        self.sync_mesh(ctx.actor_ref().clone()).await;
        // The name the QR shows: the caller's, else the mesh's, else ours.
        let name = match m
            .name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
        {
            Some(n) => n,
            None => match mesh::actor() {
                Some(a) => match a.ask(mesh::Status).await {
                    Ok(s) => s.mesh_name.unwrap_or(s.self_name),
                    _ => self.ctx.lock().name().to_owned(),
                },
                None => self.ctx.lock().name().to_owned(),
            },
        };
        let mut st = self.ctx.lock();
        if st.devices.len() >= st.cfg.max_devices {
            return Err(format!(
                "max_devices ({}) reached; revoke one first",
                st.cfg.max_devices
            ));
        }
        let (pending_id, psk, expires_ms) = st.pending.create(&name)?;
        let string = match (identity.mlkem_public(), identity.mldsa_hash()) {
            (Some(mlkem_pub), Some(mldsa_hash)) => pairing::build_v3(
                &st.cfg.relay,
                &identity.public,
                &psk,
                &name,
                Some(&pending_id),
                mlkem_pub,
                &mldsa_hash,
            ),
            (Some(mlkem_pub), None) => pairing::build_v2(
                &st.cfg.relay,
                &identity.public,
                &psk,
                &name,
                Some(&pending_id),
                mlkem_pub,
            ),
            _ => pairing::build(
                &st.cfg.relay,
                &identity.public,
                &psk,
                &name,
                Some(&pending_id),
            ),
        };
        Ok(PairingPayload {
            string,
            expires_ms,
            pending_id,
        })
    }
}

impl Message<DropGuest> for LinkActor {
    type Reply = ();

    async fn handle(&mut self, m: DropGuest, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let st = self.ctx.lock();
        // Each conn task (either uplink — a guest may arrive on the mesh identity, 69 §5) sends
        // CLOSE 0 and removes itself.
        for c in st.all_conns().filter(|c| c.matches_key(&m.key)) {
            c.cancel.cancel();
        }
    }
}

impl Message<SetPush> for LinkActor {
    type Reply = Result<PushState, PushRegisterError>;

    async fn handle(&mut self, m: SetPush, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (changed, state) = {
            let mut st = self.ctx.lock();
            let Some(row_id) = st.devices.by_key(&m.key).map(|r| r.id.clone()) else {
                return Err(PushRegisterError {
                    code: rpc_core::UNAUTHORIZED,
                    message: "unknown or revoked device".into(),
                });
            };
            let push_reg = match m.reg {
                Some(reg) => {
                    let on_mesh = st.mesh_conns.values().any(|c| c.device == Some(m.key));
                    let on_engine = st.conns.values().any(|c| c.device == Some(m.key));
                    let via = if on_mesh {
                        st.mesh_identity
                            .as_ref()
                            .or(st.identity.as_ref())
                            .map(|i| i.id.clone())
                    } else if on_engine {
                        st.identity
                            .as_ref()
                            .or(st.mesh_identity.as_ref())
                            .map(|i| i.id.clone())
                    } else {
                        st.mesh_identity
                            .as_ref()
                            .or(st.identity.as_ref())
                            .map(|i| i.id.clone())
                    };
                    let Some(via) = via else {
                        return Err(PushRegisterError {
                            code: rpc_core::ASK_FAILED,
                            message: "no link identity available".into(),
                        });
                    };
                    Some(push::validate_registration(reg, via, identity::now_ms())?)
                }
                None => None,
            };
            let changed =
                st.devices
                    .set_push(&row_id, push_reg)
                    .ok_or_else(|| PushRegisterError {
                        code: rpc_core::UNAUTHORIZED,
                        message: "unknown or revoked device".into(),
                    })?;
            let state = PushState {
                enabled: st.cfg.push,
                relay_push: st
                    .active_push_uplink()
                    .is_some_and(|u| u.caps & uplink::CAP_PUSH != 0),
            };
            (changed, state)
        };
        if changed {
            self.ctx.rt.publish(LinkEvent::DevicesChanged).await;
        }
        Ok(state)
    }
}

impl Message<SetWidgetPush> for LinkActor {
    type Reply = Result<PushState, PushRegisterError>;

    async fn handle(
        &mut self,
        m: SetWidgetPush,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (changed, state) = {
            let mut st = self.ctx.lock();
            let Some(row_id) = st.devices.by_key(&m.key).map(|r| r.id.clone()) else {
                return Err(PushRegisterError {
                    code: rpc_core::UNAUTHORIZED,
                    message: "unknown or revoked device".into(),
                });
            };
            let widget_reg = match m.reg {
                Some(reg) => {
                    let on_mesh = st.mesh_conns.values().any(|c| c.device == Some(m.key));
                    let on_engine = st.conns.values().any(|c| c.device == Some(m.key));
                    let via = if on_mesh {
                        st.mesh_identity
                            .as_ref()
                            .or(st.identity.as_ref())
                            .map(|i| i.id.clone())
                    } else if on_engine {
                        st.identity
                            .as_ref()
                            .or(st.mesh_identity.as_ref())
                            .map(|i| i.id.clone())
                    } else {
                        st.mesh_identity
                            .as_ref()
                            .or(st.identity.as_ref())
                            .map(|i| i.id.clone())
                    };
                    let Some(via) = via else {
                        return Err(PushRegisterError {
                            code: rpc_core::ASK_FAILED,
                            message: "no link identity available".into(),
                        });
                    };
                    Some(push::validate_widget_registration(
                        reg,
                        via,
                        identity::now_ms(),
                    )?)
                }
                None => None,
            };
            let changed = st
                .devices
                .set_widget_push(&row_id, widget_reg)
                .ok_or_else(|| PushRegisterError {
                    code: rpc_core::UNAUTHORIZED,
                    message: "unknown or revoked device".into(),
                })?;
            let state = PushState {
                enabled: st.cfg.push,
                relay_push: st
                    .active_push_uplink()
                    .is_some_and(|u| u.caps & uplink::CAP_PUSH != 0),
            };
            (changed, state)
        };
        if changed {
            self.ctx.rt.publish(LinkEvent::DevicesChanged).await;
        }
        Ok(state)
    }
}

impl Message<widgets::PutWidgetSnapshot> for LinkActor {
    type Reply = Result<widgets::PutSnapshotReport, widgets::WidgetMailboxError>;

    async fn handle(
        &mut self,
        m: widgets::PutWidgetSnapshot,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if !widgets::is_valid_widget_id(&m.widget_id) {
            return Err(widgets::WidgetMailboxError::InvalidWidgetId(m.widget_id));
        }
        if m.bytes.len() > widgets::MAX_PLAINTEXT_BYTES {
            return Err(widgets::WidgetMailboxError::SnapshotTooLarge {
                len: m.bytes.len(),
                max: widgets::MAX_PLAINTEXT_BYTES,
            });
        }

        struct Target {
            device_id: String,
            device_pub: [u8; 32],
            engine_priv: [u8; 32],
            widget_push: Option<WidgetPushReg>,
        }

        let (relay_url, push_enabled, uplink, targets) = {
            let st = self.ctx.lock();
            let serve_mesh = self.mesh_ready && self.follower.holding;
            let eng = st.identity.as_ref();
            let mesh = st.mesh_identity.as_ref().filter(|_| serve_mesh);
            let mut targets = Vec::new();
            for r in st.devices.rows() {
                let via = r
                    .widget_push
                    .as_ref()
                    .map(|w| w.via.as_str())
                    .or_else(|| r.push.as_ref().map(|p| p.via.as_str()));
                let id_for_dev = match via {
                    Some(v) if mesh.is_some_and(|m| m.id == v) => mesh,
                    Some(v) if eng.is_some_and(|e| e.id == v) => eng,
                    Some(_) => None, // belongs to mesh hub we do not currently hold
                    None => mesh.or(eng),
                };
                if let Some(id) = id_for_dev {
                    targets.push(Target {
                        device_id: r.id.clone(),
                        device_pub: r.key,
                        engine_priv: id.private,
                        widget_push: r.widget_push.clone(),
                    });
                }
            }
            (
                st.cfg.relay.clone(),
                st.cfg.push,
                st.active_push_uplink().cloned(),
                targets,
            )
        };

        let mut report = widgets::PutSnapshotReport::default();
        if targets.is_empty() {
            return Ok(report);
        }

        let client = widgets::WidgetMailboxClient::new(&relay_url)?;
        let can_push = push_enabled
            && uplink
                .as_ref()
                .is_some_and(|u| u.caps & uplink::CAP_PUSH != 0);

        for target in targets {
            let keys = match widgets::MailboxKeys::derive_engine(
                &target.engine_priv,
                &target.device_pub,
            ) {
                Ok(k) => k,
                Err(e) => {
                    tracing::warn!(device = %target.device_id, err = %e, "widgets: key derivation failed");
                    report.upload_failed += 1;
                    continue;
                }
            };
            // Always upload the latest encrypted snapshot to the relay mailbox first so
            // timeline refreshes and coalesced pushes read the freshest state.
            if let Err(e) = client.put_encrypted(&keys, &m.widget_id, &m.bytes).await {
                tracing::debug!(
                    device = %target.device_id,
                    widget = %m.widget_id,
                    err = %e,
                    "widgets: mailbox upload failed"
                );
                report.upload_failed += 1;
                continue;
            }
            report.uploaded += 1;

            let Some(wp) = target.widget_push.as_ref() else {
                continue;
            };
            if !can_push {
                continue;
            }
            let Some(up) = uplink.as_ref() else {
                continue;
            };
            let now = tokio::time::Instant::now();
            match self.widget_push_budget.decide(&target.device_id, now) {
                widgets::PushDecision::SendNow => {
                    if let Some(payload) = push::encode_widget_push_payload(&target.device_id, wp)
                        && up
                            .out
                            .try_send(uplink::frame(uplink::OP_PUSH, 0, &payload))
                            .is_ok()
                    {
                        report.pushed += 1;
                    }
                }
                widgets::PushDecision::CoalesceAfter(delay) => {
                    report.coalesced += 1;
                    let me = ctx.actor_ref().clone();
                    let dev_id = target.device_id.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(delay).await;
                        let _ = me
                            .tell(widgets::FlushWidgetPush { device_id: dev_id })
                            .await;
                    });
                }
                widgets::PushDecision::Coalesced => {
                    report.coalesced += 1;
                }
                widgets::PushDecision::BudgetExceeded => {
                    tracing::debug!(
                        device = %target.device_id,
                        widget = %m.widget_id,
                        "widgets: Apple push budget exceeded; keeping latest snapshot in mailbox"
                    );
                    report.budget_dropped += 1;
                }
            }
        }

        Ok(report)
    }
}

impl Message<widgets::FlushWidgetPush> for LinkActor {
    type Reply = ();

    async fn handle(&mut self, m: widgets::FlushWidgetPush, _: &mut Context<Self, ()>) {
        if !self
            .widget_push_budget
            .flush(&m.device_id, tokio::time::Instant::now())
        {
            return;
        }
        let send_target = {
            let st = self.ctx.lock();
            if !st.cfg.push {
                return;
            }
            let Some(up) = st.active_push_uplink().cloned() else {
                return;
            };
            if up.caps & uplink::CAP_PUSH == 0 {
                return;
            }
            let Some(wp) = st
                .devices
                .by_id(&m.device_id)
                .and_then(|r| r.widget_push.clone())
            else {
                return;
            };
            (up, wp)
        };
        let (up, wp) = send_target;
        if let Some(payload) = push::encode_widget_push_payload(&m.device_id, &wp) {
            let _ = up.out.try_send(uplink::frame(uplink::OP_PUSH, 0, &payload));
        }
    }
}

impl Message<widgets::DeleteWidgetSnapshot> for LinkActor {
    type Reply = Result<usize, widgets::WidgetMailboxError>;

    async fn handle(
        &mut self,
        m: widgets::DeleteWidgetSnapshot,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if !widgets::is_valid_widget_id(&m.widget_id) {
            return Err(widgets::WidgetMailboxError::InvalidWidgetId(m.widget_id));
        }
        let (relay_url, targets) = {
            let st = self.ctx.lock();
            let serve_mesh = self.mesh_ready && self.follower.holding;
            let eng = st.identity.as_ref();
            let mesh = st.mesh_identity.as_ref().filter(|_| serve_mesh);
            let mut targets = Vec::new();
            for r in st.devices.rows() {
                let via = r
                    .widget_push
                    .as_ref()
                    .map(|w| w.via.as_str())
                    .or_else(|| r.push.as_ref().map(|p| p.via.as_str()));
                let id_for_dev = match via {
                    Some(v) if mesh.is_some_and(|m| m.id == v) => mesh,
                    Some(v) if eng.is_some_and(|e| e.id == v) => eng,
                    Some(_) => None,
                    None => mesh.or(eng),
                };
                if let Some(id) = id_for_dev {
                    targets.push((r.key, id.private));
                }
            }
            (st.cfg.relay.clone(), targets)
        };
        if targets.is_empty() {
            return Ok(0);
        }
        let client = widgets::WidgetMailboxClient::new(&relay_url)?;
        let mut deleted = 0usize;
        for (device_pub, engine_priv) in targets {
            if let Ok(keys) = widgets::MailboxKeys::derive_engine(&engine_priv, &device_pub)
                && client.delete(&keys, &m.widget_id).await.is_ok()
            {
                deleted += 1;
            }
        }
        Ok(deleted)
    }
}

impl Message<SetPushEnabled> for LinkActor {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetPushEnabled,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.write("push", if m.enabled { "true" } else { "false" })?;
        self.ctx.lock().cfg.push = m.enabled;
        Ok(())
    }
}

impl Message<Alerts> for LinkActor {
    type Reply = ();

    async fn handle(&mut self, m: Alerts, _: &mut Context<Self, ()>) {
        let incoming: HashSet<String> = m.0.iter().map(|n| n.id.clone()).collect();
        if !self.push_seeded {
            self.pushed = incoming;
            self.push_seeded = true;
            return;
        }
        self.pushed.retain(|id| incoming.contains(id));
        let mut new_notes = Vec::new();
        for note in m.0 {
            if self.pushed.insert(note.id.clone()) && !note.suppressed {
                new_notes.push(note);
            }
        }
        if new_notes.is_empty() {
            return;
        }
        struct PushTarget {
            device_id: String,
            device_pub: [u8; 32],
            engine_priv: [u8; 32],
            engine_id: String,
            reg: PushReg,
        }

        let (uplink, targets) = {
            let st = self.ctx.lock();
            if !st.cfg.push {
                return;
            }
            let Some(uplink) = st.active_push_uplink().cloned() else {
                return;
            };
            let eng = st.identity.as_ref();
            let mesh = st.mesh_identity.as_ref();
            let serve_mesh = self.mesh_ready && self.follower.holding;
            let targets: Vec<PushTarget> = st
                .devices
                .rows()
                .filter_map(|r| {
                    let reg = r.push.as_ref()?;
                    let via_id = if serve_mesh && mesh.is_some_and(|m| m.id == reg.via) {
                        mesh
                    } else if eng.is_some_and(|e| e.id == reg.via) {
                        eng
                    } else {
                        None
                    }?;
                    Some(PushTarget {
                        device_id: r.id.clone(),
                        device_pub: r.key,
                        engine_priv: via_id.private,
                        engine_id: via_id.id.clone(),
                        reg: reg.clone(),
                    })
                })
                .collect();
            (uplink, targets)
        };
        if targets.is_empty() {
            return;
        }
        if uplink.caps & uplink::CAP_PUSH == 0 {
            if !uplink.warned_no_push.swap(true, Ordering::Relaxed) {
                tracing::debug!("push: relay {} does not forward pushes", uplink.relay_url);
            }
            return;
        }
        let now = tokio::time::Instant::now();
        for note in &new_notes {
            let is_finished = matches!(
                note.event,
                push::EVENT_RESPONSE_READY | push::EVENT_TURN_FAILED
            );
            for target in &targets {
                if is_finished && !target.reg.turns {
                    continue;
                }
                if !self.push_buckets.take(&target.device_id, now) {
                    tracing::debug!(
                        device = %target.device_id,
                        alert = %note.id,
                        "push: per-device cap reached; dropping"
                    );
                    continue;
                }
                let encoded = if note.has_rich_meta() {
                    push::build_encrypted_push_payload(
                        &target.device_id,
                        &target.device_pub,
                        &target.engine_priv,
                        &target.engine_id,
                        note,
                        &target.reg,
                    )
                    .or_else(|| {
                        push::encode_push_payload(&target.device_id, note.event, &target.reg)
                    })
                } else {
                    push::encode_push_payload(&target.device_id, note.event, &target.reg)
                };
                let Some(payload) = encoded else {
                    tracing::debug!(
                        device = %target.device_id,
                        event = note.event,
                        "push: could not encode record; dropping"
                    );
                    continue;
                };
                if let Err(e) = uplink
                    .out
                    .try_send(uplink::frame(uplink::OP_PUSH, 0, &payload))
                {
                    tracing::debug!(
                        device = %target.device_id,
                        "push: uplink outbound queue unavailable; dropping ({e})"
                    );
                }
            }
        }
    }
}

impl Message<PushGone> for LinkActor {
    type Reply = ();

    async fn handle(&mut self, m: PushGone, _: &mut Context<Self, ()>) {
        let cleared = {
            let mut st = self.ctx.lock();
            let alert_target = st.devices.rows().find_map(|r| {
                let p = r.push.as_ref()?;
                (push::push_tag(&r.id, &p.token) == m.tag).then(|| (r.id.clone(), r.name.clone()))
            });
            if let Some((id, name)) = alert_target {
                let _ = st.devices.set_push(&id, None);
                Some((name, "alert"))
            } else {
                let widget_target = st.devices.rows().find_map(|r| {
                    let wp = r.widget_push.as_ref()?;
                    (push::widget_push_tag(&r.id, &wp.token) == m.tag)
                        .then(|| (r.id.clone(), r.name.clone()))
                });
                if let Some((id, name)) = widget_target {
                    let _ = st.devices.set_widget_push(&id, None);
                    Some((name, "widget"))
                } else {
                    None
                }
            }
        };
        if let Some((name, kind)) = cleared {
            tracing::debug!(
                "push: {}'s {kind} token is gone ({})",
                name,
                push::gone_reason_name(m.reason)
            );
            self.ctx.rt.publish(LinkEvent::DevicesChanged).await;
        }
    }
}

#[async_trait::async_trait]
impl runtime::Plugin for LinkPlugin {
    fn name(&self) -> &'static str {
        "link"
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let cfg: LinkConfig = rt.section("link").unwrap_or_else(|e| {
            tracing::debug!("no [link] config section, using defaults: {e}");
            LinkConfig::default()
        });
        let dir = rt.data_dir.join("link");
        // The pre-69 per-engine device list: gone once, whatever the config says.
        devices::remove_legacy(&dir);
        let identity = if cfg.enabled {
            match Identity::load_or_create(&dir) {
                Ok(id) => Some(id),
                Err(e) => {
                    tracing::warn!("link identity unavailable: {e:#}; link stays off");
                    None
                }
            }
        } else {
            None
        };
        let enabled = cfg.enabled && identity.is_some();
        // 69 decision 3: the registry is `link.sqlite`, replicated once the
        // replica plugin is up (it starts after this one); memory only when
        // the file cannot be opened. The vault seals pending PSKs.
        let store = match store::Store::open(&rt.data_dir.join(store::DB)).await {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!("link.sqlite unavailable ({e:#}); devices are memory only");
                None
            }
        };
        let devices = match &store {
            Some(s) => Devices::open(s.clone()).await,
            None => Devices::empty(),
        };
        let mut vault_rx = secrets::watch(rt).await;
        let (vault, waiting_unseal) = match vault_rx.borrow_and_update().clone() {
            secrets::VaultState::Unsealed(v) => (Some(v), false),
            secrets::VaultState::Sealed => {
                tracing::info!("link: vault sealed; waiting for unseal");
                (None, true)
            }
            secrets::VaultState::Unavailable => (None, false),
        };
        if let Some(pool) = store.as_ref().map(|s| s.pool().clone()) {
            let rt2 = rt.clone();
            tokio::spawn(async move {
                if rt2
                    .lookup_when::<replica::Replica>(replica::REPLICA_ACTOR)
                    .await
                    .is_none()
                {
                    return;
                }
                match replica::attach(&pool, store::TABLES).await {
                    Ok(_) => tracing::info!("link: devices/pending replicated"),
                    Err(e) => tracing::info!("link: replication unavailable ({e}); local only"),
                }
            });
        }
        let state = State {
            cfg,
            hostname: platform::process::hostname().to_owned(),
            identity,
            devices,
            pairing: None,
            pending: devices::Pending::new(store.clone(), vault),
            mesh_identity: None,
            mesh: None,
            connected: false,
            conns: Default::default(),
            mesh_conns: Default::default(),
            uplink: None,
            mesh_uplink: None,
            mesh_uplink_gen: 0,
            guests: Default::default(),
        };
        let ctx = Ctx::new(rt.clone(), state);
        let mut actor = LinkActor {
            ctx: ctx.clone(),
            config_path: rt.data_dir.join("config.yaml"),
            uplink: None,
            pair_timer: None,
            follower: mesh::lease::Follower::default(),
            mesh: None,
            mesh_loading: false,
            mesh_ready: false,
            pushed: HashSet::new(),
            push_seeded: false,
            push_buckets: push::PushRateLimiter::default(),
            widget_push_budget: widgets::WidgetPushBudget::default(),
        };
        if enabled {
            actor.start_uplink();
        } else {
            tracing::info!("link disabled by config");
        }
        let actor: ActorRef<LinkActor> =
            LinkActor::spawn_with_mailbox(actor, runtime::subscriber_mailbox());
        ctx.set_actor(actor.clone());
        actor.register(LINK_ACTOR)?;
        // 69 §2: the hub serves the mesh identity; the tables follow the replica.
        if waiting_unseal {
            let ctx_wait = ctx.clone();
            let store_wait = store.clone();
            let shutdown = rt.shutdown.clone();
            tokio::spawn(async move {
                let vault = tokio::select! {
                    () = shutdown.cancelled() => return,
                    v = secrets::wait_unsealed(&mut vault_rx) => match v {
                        Some(v) => v,
                        None => return,
                    },
                };
                ctx_wait.lock().pending.set_vault(vault);
                if let Some(s) = store_wait
                    && let Ok(rows) = s.pending().await
                {
                    ctx_wait.lock().pending.reload(rows);
                }
                tracing::info!("link: vault unsealed; credentials loaded");
            });
        }
        follow::start(rt, &actor, ctx, store).await;
        // 224 §16.12: a link claim stored before a restart arms again (or is dropped when dead).
        let (me, data_dir) = (actor.clone(), rt.data_dir.clone());
        tokio::spawn(async move { claim::rearm(&data_dir, &me).await });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn qr_renders_pairing_string() {
        let key = super::pairing::build("wss://relay.example", &[1; 32], &[2; 32], "Mac", None);
        let q = super::qr(&key);
        assert!(q.lines().count() > 10, "{q}");
    }

    #[test]
    fn yaml_str_round_trips_quote_backslash_newline() {
        let s = "a \"q\" \\ b\nc";
        let v: String = serde_yaml::from_str(&super::yaml_str(s)).unwrap();
        assert_eq!(v, s);
    }
}

#[cfg(test)]
mod mesh_link_tests {
    use super::*;

    /// 184 §7.2 (W-v): the pub-only read never mints; only the holder mints, once; both answer
    /// the public id of the one `mesh/device_key` (the id the mesh uplink registers).
    #[tokio::test]
    async fn the_mesh_link_id_is_read_anywhere_and_minted_on_the_holder_only() {
        let dir = tempfile::tempdir().unwrap();
        let vault = secrets::Vault::open(dir.path(), secrets::KeyStore::File)
            .await
            .unwrap();
        assert_eq!(mesh_link_id(&vault).unwrap(), None);
        assert!(
            vault.mesh_device_key_if_set().unwrap().is_none(),
            "never minted by a read"
        );
        assert_eq!(
            mint_mesh_link_id(&vault, false).await.unwrap_err(),
            "not the hub"
        );
        assert!(
            vault.mesh_device_key_if_set().unwrap().is_none(),
            "a follower never mints"
        );
        let minted = mint_mesh_link_id(&vault, true).await.unwrap();
        let key = vault.mesh_device_key_if_set().unwrap().unwrap();
        assert_eq!(minted, Identity::from_private(*key).id);
        assert_eq!(
            mesh_link_id(&vault).unwrap().as_deref(),
            Some(minted.as_str())
        );
        assert_eq!(
            mint_mesh_link_id(&vault, true).await.unwrap(),
            minted,
            "minted once"
        );
    }

    /// 241 review fix 3: a slower `existing_mesh_identity` read without ML-KEM must not overwrite
    /// an already-cached ML-KEM identity for the same X25519 private key.
    #[tokio::test]
    async fn cache_mesh_identity_does_not_regress_mlkem_to_none() {
        let priv_key = [7u8; 32];
        let with_mlkem = Identity::from_private_and_mlkem(priv_key, &[9u8; 64]);
        let without_mlkem = Identity::from_private(priv_key);
        let ctx = crate::mesh_uplink::testing::ctx("ws://x", None, None);

        let first = cache_mesh_identity(&ctx, with_mlkem.clone());
        assert!(first.mlkem.is_some());

        let second = cache_mesh_identity(&ctx, without_mlkem);
        assert!(second.mlkem.is_some(), "must keep existing ML-KEM identity");
        assert_eq!(
            second.mlkem_public(),
            with_mlkem.mlkem_public(),
            "returned identity matches cached ML-KEM key"
        );
        assert_eq!(
            ctx.lock()
                .mesh_identity
                .as_ref()
                .and_then(|i| i.mlkem_public()),
            with_mlkem.mlkem_public(),
            "state must retain ML-KEM identity"
        );

        // A genuinely different private key (e.g. after rotation) replaces the cached identity.
        let rotated = Identity::from_private([8u8; 32]);
        let third = cache_mesh_identity(&ctx, rotated.clone());
        assert_eq!(third.private, rotated.private);
        assert!(third.mlkem.is_none());
    }
}
