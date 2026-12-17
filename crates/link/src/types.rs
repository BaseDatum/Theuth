//! Wire-visible types and actor messages of the link plugin (design doc 31 §6.2).
//!
//! This file is the contract `rpc` (methods), `tui` (`/link`) and the desktop
//! UI (bindings) code against. Shapes here are final; behaviour lives in the
//! sibling modules.

use serde::{Deserialize, Serialize};

/// Registry name of the [`crate::LinkActor`].
pub const LINK_ACTOR: &str = "link";

fn default_true() -> bool {
    true
}

/// `link:` config section (31 §6.1).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkConfig {
    /// `false`: nothing dials out; the engine `identity` stays on disk.
    pub enabled: bool,
    /// Relay WebSocket origin, e.g. `wss://relay.theuth.io` or `ws://127.0.0.1:8787`.
    pub relay: String,
    /// Display name in the pairing string and on devices; `""` → hostname.
    pub name: String,
    /// Refuse new pairings past this many devices.
    pub max_devices: usize,
    /// Guest (`/d`) handshakes admitted per minute (59 §8.3, §11); a guest handshake costs one DH.
    pub guest_handshakes_per_minute: u32,
    /// Send remote push notifications for registered devices (42 §5.2); default `true`.
    #[serde(default = "default_true")]
    pub push: bool,
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            relay: "wss://relay.theuth.io".to_owned(),
            name: String::new(),
            max_devices: 16,
            guest_handshakes_per_minute: 10,
            push: true,
        }
    }
}

/// A paired device as the UIs list it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Device {
    /// First 8 chars of `base64url(static pub)`; stable, shown in the UI.
    pub id: String,
    /// User-visible name (from `PairHello.name`; renamable).
    pub name: String,
    /// `ios` | `macos` | `web` | … (from `PairHello.platform`).
    pub platform: String,
    /// Unix ms.
    pub paired_at_ms: u64,
    /// Unix ms of the last connection close; `0` while never seen.
    pub last_seen_ms: u64,
    /// A session conn is open right now.
    pub online: bool,
    /// Push notification token registered for this device (42 §5.2; token itself is never exposed).
    #[serde(default)]
    pub push: bool,
}

/// A pending pairing: the string the QR encodes (31 §4.4) and when it dies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Pairing {
    /// `https://<relay-host>/link#1.<b64url(pub‖secret)>.<b64url(name)>`.
    pub key: String,
    /// Unix ms.
    pub expires_at_ms: u64,
}

/// The mesh identity's uplink (69 §3): what this engine serves as the hub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MeshLink {
    /// `base64url(mesh static pub)`, 43 chars — what devices dial (`/h/<device_id>`).
    pub device_id: String,
    /// This engine holds the lease and its mesh uplink is registered.
    pub connected: bool,
}

/// One row of the replicated device registry (69 §3), revoked rows included
/// — `devices_list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DeviceInfo {
    /// First 8 chars of `base64url(static pub)`.
    pub id: String,
    /// User-visible name.
    pub name: String,
    /// `ios` | `macos` | `web` | `theuth` | …
    pub platform: String,
    /// Unix ms.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub paired_ms: u64,
    /// Unix ms of the last session close; `0` while never seen.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub last_seen_ms: u64,
    /// `revoked_ms` is set: refused by every hub.
    pub revoked: bool,
    /// Push notification token registered for this device (42 §5.2; token itself is never exposed).
    #[serde(default)]
    pub push: bool,
}

/// `device_pair_start` reply (69 decision 4): what the QR encodes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PairingPayload {
    /// `https://<relay-host>/link#1.<b64url(mesh pub‖psk)>.<b64url(name)>.<b64url(pending_id)>`.
    pub string: String,
    /// Unix ms; the `pending` row dies then (5 min).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expires_ms: u64,
    /// The `pending` row id (the string's 4th part).
    pub pending_id: String,
}

/// `device_pair_claim` reply (224 §16.12): the engine identity's pairing is armed with a one-time
/// link claim and this engine is (being) parked on the relay under `id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ClaimAccepted {
    /// The relay rendezvous id (a hash of the claim's PSK; not secret).
    pub id: String,
    /// Unix ms; the claim dies then.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expires_ms: u64,
}

/// `link_status` reply.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct LinkStatus {
    /// `link.enabled`.
    pub enabled: bool,
    /// `link.relay`.
    pub relay: String,
    /// Effective display name (`link.name` or hostname).
    pub name: String,
    /// `base64url(static pub)`, 43 chars; `None` until an identity exists.
    /// The engine's link id (historically 'harness'); the field name is kept for wire compatibility.
    pub harness_id: Option<String>,
    /// The uplink is registered with the relay.
    pub connected: bool,
    /// Every paired device.
    pub devices: Vec<Device>,
    /// The pending pairing, if any.
    pub pairing: Option<Pairing>,
    /// The mesh identity (69): `None` until the mesh device key was loaded.
    pub mesh: Option<MeshLink>,
    /// `link.push`: whether this engine sends push notifications (42 §5.2).
    #[serde(default = "default_true")]
    pub push: bool,
}

/// Web Push encryption keys (reserved for UnifiedPush / family 3, 42 §5.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WebPushKeys {
    /// Base64url P-256 ECDH public key.
    pub p256dh: String,
    /// Base64url authentication secret.
    pub auth: String,
}

/// Input to `device_push_register` (42 §5.2, §5.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PushRegistration {
    /// `1` = APNs, `2` = FCM (FID). `3` (UnifiedPush) is reserved and rejected.
    pub family: u8,
    /// APNs: 64 hex chars; FCM: 1..=512 printable ASCII FID.
    pub token: String,
    /// Bundle ID / Android package (`[A-Za-z0-9._-]+`, 1..=155 chars).
    pub app: String,
    /// APNs sandbox endpoint flag (must be `false` for FCM).
    #[serde(default)]
    pub sandbox: bool,
    /// Reserved for UnifiedPush (family 3); must be `None` for APNs/FCM.
    #[serde(default)]
    pub keys: Option<WebPushKeys>,
    /// Deliver Finished-class pushes (`Response ready`, `Turn failed`) to this device;
    /// `None` or `Some(true)` delivers them, `Some(false)` suppresses them (`Needs you` still delivers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub turns: Option<bool>,
}

/// Reply from `device_push_register` (42 §5.2, §5.4).
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PushState {
    /// Whether `link.push` is enabled on this engine.
    pub enabled: bool,
    /// Whether the active relay uplink advertised push support (`caps & 0x01 != 0`).
    pub relay_push: bool,
}

/// Events the link plugin publishes (31 §6.2). One stream, one `match`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type")]
pub enum LinkEvent {
    /// Uplink registered with / lost the relay.
    LinkRelay {
        /// Registered right now.
        connected: bool,
    },
    /// A pairing started (`Some`) or ended — expired, consumed or cancelled (`None`).
    LinkPairing {
        /// The pairing string.
        key: Option<String>,
        /// Unix ms.
        expires_at_ms: Option<u64>,
    },
    /// A device completed pairing.
    LinkPaired {
        /// The new row.
        device: Device,
    },
    /// A device's session conn opened or closed.
    LinkDevice {
        /// `Device.id`.
        id: String,
        /// Open right now.
        online: bool,
    },
    /// A device was revoked; its conns are closed.
    LinkRevoked {
        /// `Device.id`.
        id: String,
    },
    /// The mesh uplink (69 §2) registered with / lost the relay — this engine
    /// started or stopped serving paired devices as the hub.
    MeshRelay {
        /// Registered right now.
        connected: bool,
    },
    /// A device completed pairing against the mesh identity (69); the row is
    /// in the replicated registry.
    DevicePaired {
        /// `Device.id`.
        id: String,
    },
    /// The device registry changed (pair, rename, revoke, a replicated row);
    /// `devices_list` again.
    DevicesChanged,
}

impl wire::WireEvent for LinkEvent {
    const TOPIC: &'static str = "link.events";
    const VERSION: u32 = 1;
    /// 216 §7.3 (a): `LinkPairing.key` pairs a device to this engine.
    const DROP: &'static [&'static str] = &["LinkPairing"];
}

/// `ask` → [`LinkStatus`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Status;

/// 184 §7.2 (W-v): `ask` → `Result<String, String>`: the mesh link id (the public id of
/// `mesh/device_key`), read only: never mints the key, never caches it in the Link state, needs no
/// Link. `Err` when the mesh has no key yet (the home then asks the holder's `link_mesh_id`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MeshLinkId;

/// 184 §7.2: the `doc_link_create` error (`ASK_FAILED`) when Link is off on the home, the mesh has
/// no `mesh/device_key` yet and no holder answers `link_mesh_id`; the Share dialog offers Retry.
pub const MESH_LINK_UNAVAILABLE: &str = "mesh_link_unavailable";

/// `ask` → `Result<(), String>`: turn the uplink on/off (persisted to
/// `config.yaml`); `relay: Some` also rewrites `link.relay` and reconnects.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Enable {
    /// New `link.enabled`.
    pub enabled: bool,
    /// New `link.relay`, if changing.
    pub relay: Option<String>,
}

/// `ask` → `Result<Pairing, String>`: start (or restart) the single pending
/// pairing; publishes `LinkPairing { key: Some }`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Pair;

/// `ask` → `()`: drop the pending pairing; publishes `LinkPairing { key: None }`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CancelPair;

/// `ask` → `Result<(), String>`: set the harness display name (persisted as `link.name`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rename {
    /// New name; empty → hostname.
    pub name: String,
}

/// `ask` → `Result<(), String>`: rename a paired device.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RenameDevice {
    /// `Device.id`.
    pub id: String,
    /// New name.
    pub name: String,
}

/// `ask` → `Result<(), String>`: revoke an active device — close its conns, set `revoked_ms`
/// (the row stays, refused by every hub), publish `LinkRevoked` and `DevicesChanged`. A no-op on
/// an already revoked device.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Revoke {
    /// `Device.id`.
    pub id: String,
}

/// `ask` → `Result<(), String>`: delete a device across the mesh — close its conns, revoke it
/// when active (so a delete that loses to a concurrent write elsewhere leaves it revoked), then
/// delete its row; publishes `LinkRevoked` (when it was active) and `DevicesChanged`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteDevice {
    /// `Device.id`.
    pub id: String,
}

/// 183 D11: `ask` → `Result<u32, String>`: the mesh's `mesh/device_key` was just reset, so
/// every phone and iPad must re-pair: each active device is revoked (the row stays; scanning a
/// new QR reactivates it), the cached mesh identity is dropped and the mesh uplink restarts
/// under the new key. The count of devices revoked.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct ResetDevices;

/// `ask` → `Vec<DeviceInfo>`: every registry row, revoked included (69 §3).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DevicesList;

/// `ask` → `Result<PairingPayload, String>`: a pairing for the MESH identity
/// (69 decision 4): loads `mesh/device_key`, writes a `pending` row (any
/// engine may; the hub accepts). `name: None` → the mesh's name.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DevicePairStart {
    /// The name the QR shows (3rd part).
    pub name: Option<String>,
}

/// `ask` → `()`: close every mode-2 conn of `key` (59 §8.4: `doc_member_revoke`); the static is not
/// a device, so nothing else changes. Its next `IK` completes and its first member call is refused.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DropGuest {
    /// The guest's X25519 static.
    pub key: [u8; 32],
}

/// Serves one ACP conn (32 §4.3) over a record channel; ends when either half closes.
pub type AcpServe = std::sync::Arc<
    dyn Fn(runtime::Runtime, crate::RecordChannel) -> futures::future::BoxFuture<'static, ()>
        + Send
        + Sync,
>;

/// `tell` → `()`: rpc hands link what conns dispatch into (mode 0 → `methods`,
/// mode 1 → `acp`). Sent once by `rpc_compose::RpcPlugin::start`; a second send is ignored.
pub struct SetDispatch {
    /// jsonrpsee methods a mode-0 conn's records go through (`raw_json_request`).
    pub methods: jsonrpsee::Methods,
    /// ACP agent half a mode-1 conn hands its [`crate::RecordChannel`] to.
    pub acp: AcpServe,
}

/// Error returned by [`SetPush`], preserving the JSON-RPC error code (`INVALID_PARAMS` / `UNAUTHORIZED`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRegisterError {
    /// JSON-RPC error code (`-32602` invalid params, `-32002` unauthorized, `-32000` failed).
    pub code: i32,
    /// Human-readable error message.
    pub message: String,
}

impl std::fmt::Display for PushRegisterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PushRegisterError {}

/// `ask` → `Result<PushState, PushRegisterError>`: register or clear push for device static `key` (42 §5.5).
#[derive(Clone, Debug)]
pub struct SetPush {
    /// Authenticated device's X25519 static public key.
    pub key: [u8; 32],
    /// `Some` registers/updates push; `None` clears it.
    pub reg: Option<PushRegistration>,
}

/// Input for registering a paired iOS device's WidgetKit APNs push token (T-822).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WidgetPushRegistration {
    /// Variable-length APNs WidgetKit push token as hex (`2..=512` hex chars / `1..=256` raw bytes).
    pub token: String,
    /// Base bundle ID (e.g. `io.theuth.ios`); a trailing `.push-type.widgets` is accepted and normalized.
    /// If empty, falls back to `topic` (with `.push-type.widgets` stripped).
    #[serde(default)]
    pub app: String,
    /// Optional explicit APNs widget topic (e.g. `io.theuth.ios.push-type.widgets`), accepted from the iOS bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// APNs sandbox flag (`true` for dev/Xcode builds, `false` for TestFlight/App Store).
    /// Must follow the iOS build environment (`#if DEBUG` / provisioning `aps-environment`).
    #[serde(default)]
    pub sandbox: bool,
    /// Optional active widget IDs currently installed on the device (accepted from the iOS bridge).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widget_ids: Vec<String>,
}

/// `ask` → `Result<PushState, PushRegisterError>`: register or clear WidgetKit push token for device static `key` (T-822).
#[derive(Clone, Debug)]
pub struct SetWidgetPush {
    /// Authenticated device's X25519 static public key.
    pub key: [u8; 32],
    /// `Some` registers/updates the widget push token; `None` clears it.
    pub reg: Option<WidgetPushRegistration>,
}

/// `ask` → `Result<(), String>`: toggle `link.push` in `config.yaml` and live state (42 §5.5).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetPushEnabled {
    /// New `link.push` value.
    pub enabled: bool,
}

/// One alert from `rpc-compose::push_feed` (42 §5.5).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlertNote {
    /// Stable episode id (`<item id>@<at_ms>`).
    pub id: String,
    /// Wire event code: `1` = Response ready, `2` = Needs you, `3` = Turn failed.
    pub event: u8,
    /// Owning session id, when session-born (`aps.thread-id` and `theuth.session`).
    pub session: Option<String>,
    /// Turn / seq identifier if available (`theuth.turn`).
    pub turn: Option<String>,
    /// Attention item id for `needs_you` (`theuth.attention`).
    pub attention: Option<String>,
    /// Agent or session display title (e.g. session title or role name).
    pub title_name: Option<String>,
    /// Project or space subtitle, if any.
    pub subtitle: Option<String>,
    /// Raw reply / question / approval text (encrypted end-to-end before leaving the engine).
    pub body: Option<String>,
    /// When `true`, record the alert episode in `LinkActor::pushed` without emitting `OP_PUSH`
    /// to any device (e.g. `EVENT_RESPONSE_READY` while a Talk call on that session is active).
    pub suppressed: bool,
}

impl AlertNote {
    /// Minimal bare alert (v1 wire format, no rich metadata).
    pub fn bare(id: impl Into<String>, event: u8) -> Self {
        Self {
            id: id.into(),
            event,
            ..Self::default()
        }
    }

    /// Whether this alert carries rich metadata or content requiring a v2 encrypted push record.
    pub fn has_rich_meta(&self) -> bool {
        self.session.is_some()
            || self.turn.is_some()
            || self.attention.is_some()
            || self.title_name.is_some()
            || self.subtitle.is_some()
            || self.body.is_some()
    }
}

/// `tell` from `rpc-compose::push_feed`: current full set of alert-bearing items (42 §5.5).
#[derive(Clone, Debug)]
pub struct Alerts(pub Vec<AlertNote>);

/// `tell` from `uplink` / `mesh_uplink` on receiving `0x06 PUSH_GONE` (42 §5.5).
#[derive(Clone, Debug)]
pub struct PushGone {
    /// 8-byte token tag (`SHA-256(device_id || token)[..8]`).
    pub tag: [u8; 8],
    /// `1` = unregistered, `2` = bad_token, `3` = wrong_app.
    pub reason: u8,
}

