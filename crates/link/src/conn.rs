//! One relay conn: responder handshake (IK, falling back to IKpsk2 while a
//! pairing is pending), then Noise transport records dispatched by the mode
//! byte in IK message 1 (31 §4.3, §6.2; 32 §4.2): mode 0 carries JSON-RPC
//! into `raw_json_request`, mode 1 hands the records to the ACP agent half
//! (32 §4.3).
//!
//! Two uplinks feed conns here (69 §2), told apart by [`Uplink`]: the
//! ENGINE identity's (its in-memory single pairing) and the MESH identity's
//! (the replicated `devices`/`pending` rows; registered in `State::mesh_conns`).
//! An unknown static becomes a doc guest (59 §8.3) on either; on the mesh a
//! REVOKED static (its row stays) is refused with `CLOSE 3` instead.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use jsonrpsee::core::JsonRawValue;
use serde::{Deserialize, Serialize};
use snow::{Builder, TransportState};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL;
use tokio_util::sync::CancellationToken;

use crate::devices::{Row, device_id};
use crate::identity::{
    DEVICE_AUTH_TAG_V3, ENGINE_AUTH_TAG_V3, Identity, MLDSA65_PK_LEN, MLKEM768_CT_LEN,
    MlDsaIdentity, MlKemIdentity, b64, decode_auth_frame, decode_mldsa_pub, decode_mlkem_pub,
    derive_pair_psk, derive_pair_psk_v3, derive_session_psk, derive_session_psk_v3,
    encode_auth_frame, now_ms, params, prologue_v2_for, prologue_v3_for, validate_mldsa_pub,
    verify_mldsa_tagged,
};
use crate::state::{ConnHandle, Ctx, State};
use crate::types::LinkEvent;
use crate::uplink::{self, CLOSE_NORMAL, CLOSE_REFUSED};
use rpc_core::RpcPeer;

/// Noise message ceiling.
pub const MAX_MSG: usize = 65_535;
/// Plaintext bytes per record after the flags byte (65 535 − 16 tag − 1 flags).
pub const MAX_CHUNK: usize = 65_518;
/// `theuth-link-2` `IKpsk2` msg1 payload kind byte for sessions (241 §4.1).
pub const V2_KIND_SESSION: u8 = 0x01;
/// `theuth-link-2` `IKpsk2` msg1 payload kind byte for pairings (241 §4.1).
pub const V2_KIND_PAIR: u8 = 0x02;
/// Minimum wire length of a `theuth-link-2` `IKpsk2` msg1:
/// `32(e) + 48(enc s) + 16(tag) + 1(kind) + 1088(ct) = 1185` bytes (241 §4.1).
pub const V2_MIN_MSG1_LEN: usize = 32 + 48 + 16 + 1 + MLKEM768_CT_LEN;
/// Handshake (through the first transport record) deadline (31 §4.5).
const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
/// Subscription notification buffer per request (31 §6.2).
const SUB_BUF: usize = 4096;

/// IKpsk2 msg1 payload. Tolerates unknown fields (older and newer apps).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairHello {
    /// Device display name.
    pub name: String,
    /// `ios` | `macos` | `web` | `theuth` | …
    pub platform: String,
    /// The `pending` row id from the pairing string's 4th part (69 decision
    /// 4): psk2 is mixed in after msg1, so this is how the hub picks the PSK
    /// among several replicated pending rows. `None` (older apps, engine
    /// pairings) → the single live pending row, if exactly one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
    /// Optional device ML-KEM-768 encapsulation key (base64url, 241 §4.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mlkem_pub: Option<String>,
    /// Optional device ML-DSA-65 verifying key (base64url, 2,603 chars; REQUIRED on v3 pairing, 241 link-3 §3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mldsa_pub: Option<String>,
}

/// IKpsk2 msg2 payload.
#[derive(Serialize)]
struct PairAccept<'a> {
    name: &'a str,
}

/// IK / IKpsk2 session msg2 payload.
#[derive(Serialize)]
struct SessionHello<'a> {
    name: &'a str,
    version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    mlkem_pub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mldsa_pub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    need_mldsa_pub: Option<bool>,
}

/// Policy lookup for an active (known, non-revoked) device passed to [`respond_with_policy`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceAuthPolicy {
    /// Device has completed a `theuth-link-2` (or v3) pairing or session.
    pub v2_confirmed: bool,
    /// Device has completed a `theuth-link-3` pairing or session.
    pub v3_confirmed: bool,
    /// Device row already carries an `mldsa_pub` value.
    pub has_mldsa_pub: bool,
}

/// Both halves of a mode-1 conn as the ACP agent sees them (32 §4.3). One
/// reassembled JSON-RPC message per item, no trailing newline, UTF-8 bytes.
/// Dropping the conn closes both; the ACP future ends on either.
pub struct RecordChannel {
    /// Device → harness.
    pub inbound: mpsc::Receiver<Vec<u8>>,
    /// Harness → device.
    pub outbound: mpsc::Sender<Vec<u8>>,
}

/// Outcome of reading msg1.
pub enum Handshake {
    /// Known device: continue as a session.
    Session {
        /// Transport state.
        transport: TransportState,
        /// Device static.
        key: [u8; 32],
        /// msg2 to send.
        msg2: Vec<u8>,
        /// Conn mode from the msg1 payload (32 §4.2); empty payload → 0.
        mode: u8,
        /// `true` when negotiated via `theuth-link-2` or `theuth-link-3` (`IKpsk2` kind `0x01`).
        v2: bool,
        /// `true` when negotiated via `theuth-link-3` (`IKpsk2` with `prologue_v3`).
        v3: bool,
        /// Final post-msg2 Noise handshake hash `h` (`Some` on v3, `None` on v1/v2).
        handshake_hash: Option<[u8; 32]>,
        /// `true` on v3 TOFU upgrade sessions (`SessionHello.need_mldsa_pub = true`).
        need_mldsa_pub: bool,
    },
    /// Unknown static that completed `IK` (59 §8.3): a guest conn, mode 2. Nothing but `doc_join`
    /// until `document` admits the static; the caller applies the rate limit before sending msg2.
    Guest {
        /// Transport state.
        transport: TransportState,
        /// Guest static.
        key: [u8; 32],
        /// msg2 to send.
        msg2: Vec<u8>,
        /// Noise handshake hash: what the join proof binds to.
        handshake_hash: [u8; 32],
    },
    /// Pairing: the row is written after the first record decrypts (v1/v2) or after `DeviceAuth` verifies (v3).
    Pair {
        /// Transport state.
        transport: TransportState,
        /// Device static.
        key: [u8; 32],
        /// What the device said.
        hello: PairHello,
        /// The PSK the chooser picked for this handshake.
        psk: [u8; 32],
        /// msg2 to send.
        msg2: Vec<u8>,
        /// `true` when negotiated via `theuth-link-2` or `theuth-link-3` (`IKpsk2` kind `0x02`).
        v2: bool,
        /// `true` when negotiated via `theuth-link-3` (`IKpsk2` with `prologue_v3`).
        v3: bool,
        /// Final post-msg2 Noise handshake hash `h` (`Some` on v3, `None` on v1/v2).
        handshake_hash: Option<[u8; 32]>,
        /// Decoded device ML-DSA-65 verifying key from `hello.mldsa_pub` (`Some` on v3, `None` on v1/v2).
        device_mldsa_pub: Option<Box<[u8; MLDSA65_PK_LEN]>>,
    },
}

fn static_of(hs: &snow::HandshakeState) -> Option<[u8; 32]> {
    hs.get_remote_static()?.try_into().ok()
}

/// Compatibility wrapper around [`respond_with_policy`] for callers without v3 device state.
pub fn respond(
    msg1: &[u8],
    identity: &Identity,
    name: &str,
    known: impl Fn(&[u8; 32]) -> bool,
    v2_confirmed: impl Fn(&[u8; 32]) -> bool,
    psk: impl FnOnce(Option<&str>) -> Option<[u8; 32]>,
) -> Option<Handshake> {
    respond_with_policy(
        msg1,
        identity,
        name,
        |k| {
            known(k).then(|| DeviceAuthPolicy {
                v2_confirmed: v2_confirmed(k),
                v3_confirmed: false,
                has_mldsa_pub: false,
            })
        },
        psk,
    )
}

/// Read `msg1`: tries `theuth-link-3` `IKpsk2` first (when `identity` has ML-KEM + ML-DSA and
/// `msg1.len() >= V2_MIN_MSG1_LEN`), then `theuth-link-2` `IKpsk2` (refusing v3-confirmed devices
/// when ML-DSA is enabled; advertising `SessionHello.mldsa_pub` to unconfirmed known devices),
/// then link-1 `IK` (refusing v3-confirmed and v2-confirmed devices; advertising `mlkem_pub` +
/// `mldsa_pub` to unconfirmed known devices; unknown statics → guest on modes `0 | 2`), then
/// link-1 `IKpsk2` pairing. `psk` returning `None` → `None` (CLOSE 3).
pub fn respond_with_policy(
    msg1: &[u8],
    identity: &Identity,
    name: &str,
    device: impl Fn(&[u8; 32]) -> Option<DeviceAuthPolicy>,
    psk: impl FnOnce(Option<&str>) -> Option<[u8; 32]>,
) -> Option<Handshake> {
    let mut payload = vec![0u8; MAX_MSG];
    let mut msg2 = vec![0u8; MAX_MSG];

    // 241 link-3 §3: try `theuth-link-3` IKpsk2 first when identity has both ML-KEM and ML-DSA.
    if let (Some(mlkem), Some(mldsa)) = (identity.mlkem.as_ref(), identity.mldsa.as_ref())
        && msg1.len() >= V2_MIN_MSG1_LEN
    {
        let prologue_v3 = prologue_v3_for(&identity.public, &mlkem.public, &mldsa.public_hash());
        if let Ok(mut hs) = Builder::new(params("IKpsk2").ok()?)
            .local_private_key(&identity.private)
            .ok()?
            .prologue(&prologue_v3)
            .ok()?
            .psk(2, &[0u8; 32])
            .ok()?
            .build_responder()
            && let Ok(n) = hs.read_message(msg1, &mut payload)
        {
            let key = static_of(&hs)?;
            if n < 1 + MLKEM768_CT_LEN {
                return None;
            }
            let kind = payload[0];
            let ct: [u8; MLKEM768_CT_LEN] = payload[1..1 + MLKEM768_CT_LEN].try_into().ok()?;
            let body = &payload[1 + MLKEM768_CT_LEN..n];
            let mlkem_ss = mlkem.decapsulate(&ct);
            return match kind {
                V2_KIND_SESSION => {
                    let mode = match body {
                        [] => 0,
                        [mode] => *mode,
                        _ => return None,
                    };
                    // Unknown/revoked statics are refused on v3 (never enter guest mode).
                    let policy = device(&key)?;
                    if policy.v3_confirmed && !policy.has_mldsa_pub {
                        return None;
                    }
                    let need_mldsa_pub = !policy.has_mldsa_pub;
                    let handshake_psk = derive_session_psk_v3(&mlkem_ss);
                    hs.set_psk(2, handshake_psk.as_slice()).ok()?;
                    let hello = serde_json::to_vec(&SessionHello {
                        name,
                        version: platform::version::get(),
                        mlkem_pub: None,
                        mldsa_pub: None,
                        need_mldsa_pub: need_mldsa_pub.then_some(true),
                    })
                    .ok()?;
                    let n = hs.write_message(&hello, &mut msg2).ok()?;
                    msg2.truncate(n);
                    let handshake_hash: [u8; 32] = hs.get_handshake_hash().try_into().ok()?;
                    Some(Handshake::Session {
                        transport: hs.into_transport_mode().ok()?,
                        key,
                        msg2,
                        mode,
                        v2: true,
                        v3: true,
                        handshake_hash: Some(handshake_hash),
                        need_mldsa_pub,
                    })
                }
                V2_KIND_PAIR => {
                    let hello: PairHello = serde_json::from_slice(body).ok()?;
                    // v3 pairing requires a valid ML-DSA-65 verifying key in PairHello (validate before consuming PSK).
                    let device_mldsa_pub = hello.mldsa_pub.as_deref().and_then(decode_mldsa_pub)?;
                    let pairing_psk = psk(hello.pending.as_deref())?;
                    let handshake_psk = derive_pair_psk_v3(&pairing_psk, &mlkem_ss);
                    hs.set_psk(2, handshake_psk.as_slice()).ok()?;
                    let accept = serde_json::to_vec(&PairAccept { name }).ok()?;
                    let n = hs.write_message(&accept, &mut msg2).ok()?;
                    msg2.truncate(n);
                    let handshake_hash: [u8; 32] = hs.get_handshake_hash().try_into().ok()?;
                    Some(Handshake::Pair {
                        transport: hs.into_transport_mode().ok()?,
                        key,
                        hello,
                        psk: pairing_psk,
                        msg2,
                        v2: true,
                        v3: true,
                        handshake_hash: Some(handshake_hash),
                        device_mldsa_pub: Some(Box::new(device_mldsa_pub)),
                    })
                }
                _ => None,
            };
        }
    }

    // 241 §3.3: try `theuth-link-2` IKpsk2 when identity has ML-KEM and msg1 is long enough.
    if let Some(mlkem) = identity.mlkem.as_ref()
        && msg1.len() >= V2_MIN_MSG1_LEN
    {
        let prologue_v2 = prologue_v2_for(&identity.public, &mlkem.public);
        if let Ok(mut hs) = Builder::new(params("IKpsk2").ok()?)
            .local_private_key(&identity.private)
            .ok()?
            .prologue(&prologue_v2)
            .ok()?
            .psk(2, &[0u8; 32])
            .ok()?
            .build_responder()
            && let Ok(n) = hs.read_message(msg1, &mut payload)
        {
            let key = static_of(&hs)?;
            if n < 1 + MLKEM768_CT_LEN {
                return None;
            }
            let kind = payload[0];
            let ct: [u8; MLKEM768_CT_LEN] = payload[1..1 + MLKEM768_CT_LEN].try_into().ok()?;
            let body = &payload[1 + MLKEM768_CT_LEN..n];
            let mlkem_ss = mlkem.decapsulate(&ct);
            return match kind {
                V2_KIND_SESSION => {
                    let mode = match body {
                        [] => 0,
                        [mode] => *mode,
                        _ => return None,
                    };
                    let policy = device(&key);
                    if policy.is_none() && !matches!(mode, 0 | 2) {
                        return None;
                    }
                    // 241 link-3 §2.3 C.3: refuse link-2 downgrade for v3-confirmed devices.
                    if let Some(p) = policy
                        && identity.mldsa.is_some()
                        && p.v3_confirmed
                    {
                        tracing::debug!(
                            device = %device_id(&key),
                            "refusing link-2 IKpsk2 downgrade for v3-confirmed device"
                        );
                        return None;
                    }
                    let handshake_psk = derive_session_psk(&mlkem_ss);
                    hs.set_psk(2, handshake_psk.as_slice()).ok()?;
                    let hello = serde_json::to_vec(&SessionHello {
                        name,
                        version: platform::version::get(),
                        mlkem_pub: None,
                        mldsa_pub: policy
                            .and_then(|_| identity.mldsa.as_ref().map(MlDsaIdentity::public_b64)),
                        need_mldsa_pub: None,
                    })
                    .ok()?;
                    let n = hs.write_message(&hello, &mut msg2).ok()?;
                    msg2.truncate(n);
                    if policy.is_some() {
                        Some(Handshake::Session {
                            transport: hs.into_transport_mode().ok()?,
                            key,
                            msg2,
                            mode,
                            v2: true,
                            v3: false,
                            handshake_hash: None,
                            need_mldsa_pub: false,
                        })
                    } else {
                        let handshake_hash: [u8; 32] = hs.get_handshake_hash().try_into().ok()?;
                        Some(Handshake::Guest {
                            transport: hs.into_transport_mode().ok()?,
                            key,
                            msg2,
                            handshake_hash,
                        })
                    }
                }
                V2_KIND_PAIR => {
                    let hello: PairHello = serde_json::from_slice(body).ok()?;
                    let pairing_psk = psk(hello.pending.as_deref())?;
                    let handshake_psk = derive_pair_psk(&pairing_psk, &mlkem_ss);
                    hs.set_psk(2, handshake_psk.as_slice()).ok()?;
                    let accept = serde_json::to_vec(&PairAccept { name }).ok()?;
                    let n = hs.write_message(&accept, &mut msg2).ok()?;
                    msg2.truncate(n);
                    Some(Handshake::Pair {
                        transport: hs.into_transport_mode().ok()?,
                        key,
                        hello,
                        psk: pairing_psk,
                        msg2,
                        v2: true,
                        v3: false,
                        handshake_hash: None,
                        device_mldsa_pub: None,
                    })
                }
                _ => None,
            };
        }
    }

    let prologue = identity.prologue();

    if let Ok(mut hs) = Builder::new(params("IK").ok()?)
        .local_private_key(&identity.private)
        .ok()?
        .prologue(&prologue)
        .ok()?
        .build_responder()
        && let Ok(n) = hs.read_message(msg1, &mut payload)
        && let Some(key) = static_of(&hs)
    {
        let mode = match &payload[..n] {
            [] => 0,
            [mode] => *mode,
            _ => return None,
        };
        let policy = device(&key);
        if policy.is_none() && !matches!(mode, 0 | 2) {
            return None;
        }
        // 241 review fix 4 + link-3 §2.3 C.3: responder-side anti-downgrade.
        if let Some(p) = policy {
            if identity.mlkem.is_some() && identity.mldsa.is_some() && p.v3_confirmed {
                tracing::debug!(
                    device = %device_id(&key),
                    "refusing link-1 IK downgrade for v3-confirmed device"
                );
                return None;
            }
            if identity.mlkem.is_some() && p.v2_confirmed {
                tracing::debug!(
                    device = %device_id(&key),
                    "refusing link-1 IK downgrade for v2-confirmed device"
                );
                return None;
            }
        }
        let has_mlkem = identity.mlkem.is_some();
        let hello = serde_json::to_vec(&SessionHello {
            name,
            version: platform::version::get(),
            mlkem_pub: policy.and_then(|_| identity.mlkem.as_ref().map(MlKemIdentity::public_b64)),
            mldsa_pub: policy
                .filter(|_| has_mlkem)
                .and_then(|_| identity.mldsa.as_ref().map(MlDsaIdentity::public_b64)),
            need_mldsa_pub: None,
        })
        .ok()?;
        let n = hs.write_message(&hello, &mut msg2).ok()?;
        msg2.truncate(n);
        if policy.is_some() {
            return Some(Handshake::Session {
                transport: hs.into_transport_mode().ok()?,
                key,
                msg2,
                mode,
                v2: false,
                v3: false,
                handshake_hash: None,
                need_mldsa_pub: false,
            });
        }
        let handshake_hash: [u8; 32] = hs.get_handshake_hash().try_into().ok()?;
        return Some(Handshake::Guest {
            transport: hs.into_transport_mode().ok()?,
            key,
            msg2,
            handshake_hash,
        });
    }

    // IKpsk2's psk token is in msg2: msg1 reads with a placeholder, the real
    // PSK goes in once the hello says which pending row the device holds.
    let mut hs = Builder::new(params("IKpsk2").ok()?)
        .local_private_key(&identity.private)
        .ok()?
        .prologue(&prologue)
        .ok()?
        .psk(2, &[0u8; 32])
        .ok()?
        .build_responder()
        .ok()?;
    let n = hs.read_message(msg1, &mut payload).ok()?;
    let hello: PairHello = serde_json::from_slice(&payload[..n]).ok()?;
    let key = static_of(&hs)?;
    let psk = psk(hello.pending.as_deref())?;
    hs.set_psk(2, &psk).ok()?;
    let accept = serde_json::to_vec(&PairAccept { name }).ok()?;
    let n = hs.write_message(&accept, &mut msg2).ok()?;
    msg2.truncate(n);
    Some(Handshake::Pair {
        transport: hs.into_transport_mode().ok()?,
        key,
        hello,
        psk,
        msg2,
        v2: false,
        v3: false,
        handshake_hash: None,
        device_mldsa_pub: None,
    })
}

/// Split one JSON-RPC message into plaintext records (`flags ‖ chunk`, FIN on the last).
pub fn split(text: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
    let chunks = text.len().div_ceil(MAX_CHUNK).max(1);
    (0..chunks).map(move |i| {
        let start = i * MAX_CHUNK;
        let end = (start + MAX_CHUNK).min(text.len());
        let mut rec = Vec::with_capacity(1 + end - start);
        rec.push(u8::from(i + 1 == chunks));
        rec.extend_from_slice(&text[start..end]);
        rec
    })
}

/// Maximum reassembled message size for an authenticated session (160 MiB), matching the
/// local RPC ceiling so single-request base64 attachments (and large responses up to
/// ~133.3 MiB base64) succeed over remote links.
pub const MAX_AUTH_MSG: usize = 160 * 1024 * 1024;
/// Maximum reassembled message size for a guest session (1 MiB).
pub const MAX_GUEST_MSG: usize = 1024 * 1024;
/// Maximum concurrent in-flight JSON-RPC dispatches per authenticated connection.
const MAX_AUTH_INFLIGHT: usize = 64;
/// Maximum concurrent in-flight JSON-RPC dispatches per guest connection.
const MAX_GUEST_INFLIGHT: usize = 8;

/// Error returned by [`Reassembler::push`] when a peer sends an oversized message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReassembleError {
    /// Byte limit that was exceeded.
    pub limit: usize,
}

impl std::fmt::Display for ReassembleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "reassembled message exceeds {} bytes", self.limit)
    }
}

impl std::error::Error for ReassembleError {}

/// Joins records until FIN, enforcing a hard byte cap (`max_bytes`) against OOM DoS.
pub struct Reassembler {
    buf: Vec<u8>,
    max_bytes: usize,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::with_limit(MAX_AUTH_MSG)
    }
}

impl Reassembler {
    /// Create a reassembler that rejects any message larger than `max_bytes`.
    pub fn with_limit(max_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_bytes,
        }
    }

    /// Feed one decrypted record; `Ok(Some(msg))` when it carried FIN, `Err` when the
    /// accumulated message would exceed `max_bytes`.
    pub fn push(&mut self, plain: &[u8]) -> Result<Option<Vec<u8>>, ReassembleError> {
        let Some((flags, body)) = plain.split_first() else {
            return Ok(None);
        };
        if self.buf.len().saturating_add(body.len()) > self.max_bytes {
            self.buf.clear();
            return Err(ReassembleError {
                limit: self.max_bytes,
            });
        }
        self.buf.extend_from_slice(body);
        Ok(((flags & 1) != 0).then(|| std::mem::take(&mut self.buf)))
    }
}

/// A conn task's inputs.
pub struct Conn {
    /// Shared state.
    pub ctx: Arc<Ctx>,
    /// Relay conn id.
    pub id: u32,
    /// `DATA` payloads from the relay.
    pub inbound: mpsc::Receiver<Bytes>,
    /// Frames to the relay (the uplink writer owns the sink).
    pub out: mpsc::Sender<Message>,
    /// Revoke / uplink teardown.
    pub cancel: CancellationToken,
}

impl Conn {
    async fn send(&self, payload: Vec<u8>) -> bool {
        self.out
            .send(uplink::frame(uplink::OP_DATA, self.id, &payload))
            .await
            .is_ok()
    }

    async fn close(&self, reason: u8) {
        let _ = self
            .out
            .send(uplink::frame(uplink::OP_CLOSE, self.id, &[reason]))
            .await;
    }

    /// Encrypt one JSON-RPC message as records and send them as `DATA`.
    async fn write_records(
        &self,
        transport: &mut TransportState,
        text: &[u8],
        buf: &mut [u8],
    ) -> bool {
        for rec in split(text) {
            let Ok(n) = transport.write_message(&rec, buf) else {
                return false;
            };
            if !self.send(buf[..n].to_vec()).await {
                return false;
            }
        }
        true
    }
}

/// Which uplink's identity a conn answers with (69 §2, §5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uplink {
    /// The engine's own identity: its single in-memory pairing, the engine-id share links.
    Engine,
    /// The mesh identity (`mesh/device_key`), served by the hub only: the replicated `devices` and
    /// `pending` rows, the mesh-id share links.
    Mesh,
}

impl Uplink {
    /// The conn map this uplink's conns live in.
    fn conns(self, st: &mut State) -> &mut HashMap<u32, ConnHandle> {
        match self {
            Uplink::Engine => &mut st.conns,
            Uplink::Mesh => &mut st.mesh_conns,
        }
    }
}

/// Run an engine-uplink conn to completion. Publishes `LinkDevice`/`LinkPaired`/`LinkPairing`;
/// persists `last_seen_ms` on close.
pub async fn run(c: Conn) {
    run_as(c, Uplink::Engine).await
}

/// Run a mesh-uplink conn to completion (69 §5 decision 12, Y): `IK` with the mesh static, a known
/// static = an active replicated `devices` row, the pairing PSK from the replicated `pending` rows
/// (`PairHello.pending` → `Pending::take`, else the single live row — consumed either way), and an
/// unknown static is a guest exactly as on the engine uplink ([`GUEST_METHODS`], the join deadline,
/// the rate limit). The mesh uplink supervisor (`mesh_uplink::run_once`) spawns this per `OPEN`.
pub async fn run_mesh(c: Conn) {
    run_as(c, Uplink::Mesh).await
}

/// Every exit — refused, timed out, closed — takes the conn's handle out of its map.
async fn run_as(mut c: Conn, uplink: Uplink) {
    let session = serve(&mut c, uplink).await;
    let closed = {
        let mut st = c.ctx.lock();
        uplink.conns(&mut st).remove(&c.id);
        session
            .filter(|key| st.devices.touch_last_seen(key, now_ms()))
            .map(|key| (device_id(&key), st.online(&key)))
    };
    if let Some((id, online)) = closed {
        c.ctx.rt.publish(LinkEvent::LinkDevice { id, online }).await;
    }
}

/// Handshake and records; `Some(key)` when the conn became a device session.
async fn serve(c: &mut Conn, uplink: Uplink) -> Option<[u8; 32]> {
    let deadline = Instant::now() + HANDSHAKE_DEADLINE;
    let msg1 = tokio::select! {
        _ = c.cancel.cancelled() => { c.close(CLOSE_NORMAL).await; return None }
        m = tokio::time::timeout_at(deadline, c.inbound.recv()) => match m {
            Ok(Some(b)) => b,
            Ok(None) => return None,
            Err(_) => { c.close(CLOSE_REFUSED).await; return None }
        },
    };

    struct V3Context {
        responder_mldsa: MlDsaIdentity,
        handshake_hash: [u8; 32],
        need_mldsa_pub: bool,
        expected_device_mldsa: Option<[u8; MLDSA65_PK_LEN]>,
    }

    let (hs, v3_ctx) = {
        let mut guard = c.ctx.lock();
        let full = guard.devices.len() >= guard.cfg.max_devices;
        let (hs, responder_mldsa) = match uplink {
            // The ENGINE identity's PSK is the single in-memory pairing, hint ignored.
            Uplink::Engine => {
                let st = &*guard;
                let psk = st.live_pairing().filter(|_| !full).map(|p| p.secret);
                let hs = st.identity.as_ref().and_then(|identity| {
                    respond_with_policy(
                        &msg1,
                        identity,
                        st.name(),
                        |k| st.devices.auth_policy(k),
                        |_hint| psk,
                    )
                });
                let mldsa = st.identity.as_ref().and_then(|i| i.mldsa.clone());
                (hs, mldsa)
            }
            // 69 decision 4: the PSK is the replicated pending row the hello
            // names, else the only live one; both are consumed here (a
            // second handshake with the same id gets nothing).
            Uplink::Mesh => {
                let State {
                    cfg,
                    hostname,
                    mesh_identity,
                    devices,
                    pending,
                    ..
                } = &mut *guard;
                let name = if cfg.name.is_empty() {
                    hostname.as_str()
                } else {
                    cfg.name.as_str()
                };
                let hs = mesh_identity.as_ref().and_then(|identity| {
                    respond_with_policy(
                        &msg1,
                        identity,
                        name,
                        |k| devices.auth_policy(k),
                        |hint| {
                            if full {
                                return None;
                            }
                            hint.and_then(|id| pending.take(id)).or_else(|| {
                                pending.single_live().and_then(|(id, _)| pending.take(&id))
                            })
                        },
                    )
                });
                let mldsa = mesh_identity.as_ref().and_then(|i| i.mldsa.clone());
                (hs, mldsa)
            }
        };
        let (hs, v3_ctx) = match hs {
            Some(Handshake::Session {
                v3: true,
                key,
                handshake_hash: Some(h),
                need_mldsa_pub,
                transport,
                msg2,
                mode,
                v2,
            }) => {
                let expected = if need_mldsa_pub {
                    Some(None)
                } else {
                    guard
                        .devices
                        .by_key(&key)
                        .and_then(|r| r.mldsa_pub.as_deref())
                        .and_then(decode_mldsa_pub)
                        .map(Some)
                };
                match (responder_mldsa, expected) {
                    (Some(mldsa), Some(expected_device_mldsa)) => (
                        Some(Handshake::Session {
                            transport,
                            key,
                            msg2,
                            mode,
                            v2,
                            v3: true,
                            handshake_hash: Some(h),
                            need_mldsa_pub,
                        }),
                        Some(V3Context {
                            responder_mldsa: mldsa,
                            handshake_hash: h,
                            need_mldsa_pub,
                            expected_device_mldsa,
                        }),
                    ),
                    _ => (None, None),
                }
            }
            Some(Handshake::Pair {
                v3: true,
                hello,
                handshake_hash: Some(h),
                device_mldsa_pub: Some(expected_pk),
                transport,
                key,
                psk,
                msg2,
                v2,
            }) => match responder_mldsa {
                Some(mldsa) => (
                    Some(Handshake::Pair {
                        transport,
                        key,
                        hello,
                        psk,
                        msg2,
                        v2,
                        v3: true,
                        handshake_hash: Some(h),
                        device_mldsa_pub: None,
                    }),
                    Some(V3Context {
                        responder_mldsa: mldsa,
                        handshake_hash: h,
                        need_mldsa_pub: false,
                        expected_device_mldsa: Some(*expected_pk),
                    }),
                ),
                None => (None, None),
            },
            other => (other, None),
        };
        if let Some(Handshake::Session { key, .. } | Handshake::Pair { key, .. }) = hs.as_ref()
            && let Some(h) = uplink.conns(&mut guard).get_mut(&c.id)
        {
            h.pending_key = Some(*key);
        }
        (hs, v3_ctx)
    };
    let (mut transport, key, mut pending, msg2, mode, v2) = match hs {
        Some(Handshake::Session {
            transport,
            key,
            msg2,
            mode,
            v2,
            ..
        }) => (transport, key, None, msg2, mode, v2),
        Some(Handshake::Pair {
            transport,
            key,
            hello,
            psk,
            msg2,
            v2,
            ..
        }) => (transport, key, Some((hello, psk)), msg2, 0, v2),
        Some(Handshake::Guest {
            mut transport,
            key,
            msg2,
            handshake_hash,
        }) => {
            // 69 §5: a revoked device (its row stays, `revoked_ms` set) is told 3 — the app shows
            // "revoked — pair again" — while a never-seen static is a doc guest.
            if uplink == Uplink::Mesh && c.ctx.lock().devices.is_revoked(&key) {
                tracing::debug!(conn = c.id, "revoked device on the mesh uplink; refused");
                c.close(CLOSE_REFUSED).await;
                return None;
            }
            // 59 §8.3, §11: the DH is spent; the budget decides whether msg2 goes out.
            let admitted = {
                let mut st = c.ctx.lock();
                let per_minute = st.cfg.guest_handshakes_per_minute;
                let ok = st.guests.take(per_minute, Instant::now().into_std());
                if ok && let Some(h) = uplink.conns(&mut st).get_mut(&c.id) {
                    h.device = Some(key);
                }
                ok
            };
            if !admitted {
                tracing::debug!(
                    conn = c.id,
                    "guest handshake over the per-minute budget; refused"
                );
                c.close(CLOSE_REFUSED).await;
                return None;
            }
            if !c.send(msg2).await {
                return None;
            }
            run_guest(c, &mut transport, key, handshake_hash, deadline).await;
            return None;
        }
        None => {
            c.close(CLOSE_REFUSED).await;
            return None;
        }
    };
    if !c.send(msg2).await {
        return None;
    }

    let is_v3 = v3_ctx.is_some();
    if let Some(v3) = v3_ctx {
        // 241 link-3 §2.1 & §3: ML-DSA signing and verification run outside the `State` mutex.
        // 1. Send `EngineAuth` as Responder Transport Record #0 (nonce 0) right after msg2.
        let engine_sig = v3
            .responder_mldsa
            .sign_tagged(ENGINE_AUTH_TAG_V3, &v3.handshake_hash);
        let engine_pk = pending.is_some().then_some(&v3.responder_mldsa.public);
        let engine_auth_pt = encode_auth_frame(engine_pk, &engine_sig);
        let mut buf = vec![0u8; MAX_MSG];
        let Ok(n) = transport.write_message(&engine_auth_pt, &mut buf) else {
            c.close(CLOSE_REFUSED).await;
            return None;
        };
        if !c.send(buf[..n].to_vec()).await {
            return None;
        }

        // 2. Gate on `DeviceAuth` (Initiator Transport Record #0, nonce 0) within HANDSHAKE_DEADLINE
        //    BEFORE `mark_online`, pairing commit, or any mode handler.
        let dev_auth_ct = tokio::select! {
            _ = c.cancel.cancelled() => { c.close(CLOSE_NORMAL).await; return None }
            m = tokio::time::timeout_at(deadline, c.inbound.recv()) => match m {
                Ok(Some(b)) => b,
                Ok(None) => return None,
                Err(_) => { c.close(CLOSE_REFUSED).await; return None }
            },
        };
        let Ok(n) = transport.read_message(&dev_auth_ct, &mut buf) else {
            c.close(CLOSE_REFUSED).await;
            return None;
        };
        let Some((opt_pk, dev_sig)) = decode_auth_frame(&buf[..n], v3.need_mldsa_pub) else {
            c.close(CLOSE_REFUSED).await;
            return None;
        };
        let dev_pk = if v3.need_mldsa_pub {
            let Some(pk) = opt_pk else {
                c.close(CLOSE_REFUSED).await;
                return None;
            };
            if validate_mldsa_pub(&pk).is_err() {
                c.close(CLOSE_REFUSED).await;
                return None;
            }
            pk
        } else {
            let Some(pk) = v3.expected_device_mldsa else {
                c.close(CLOSE_REFUSED).await;
                return None;
            };
            pk
        };
        if !verify_mldsa_tagged(&dev_pk, DEVICE_AUTH_TAG_V3, &v3.handshake_hash, &dev_sig) {
            c.close(CLOSE_REFUSED).await;
            return None;
        }

        // 3. Verified! Commit pairing or atomically re-check active row + confirm v3 + mark online
        //    under a single lock before dispatching any mode handler.
        if let Some((hello, psk)) = pending.take() {
            let ok = match uplink {
                Uplink::Mesh => commit_mesh_pairing(c, &key, hello, true, true).await,
                Uplink::Engine => commit_pairing(c, &key, hello, psk, true, true).await,
            };
            if !ok {
                c.close(CLOSE_REFUSED).await;
                return None;
            }
        } else {
            enum Admit {
                Ok,
                Refused,
                Cancelled,
            }
            let presented_b64 = b64(&dev_pk);
            let admit = {
                let mut st = c.ctx.lock();
                match st.devices.by_key(&key) {
                    None => Admit::Refused,
                    Some(row) => {
                        let key_ok = match row.mldsa_pub.as_deref() {
                            Some(existing) => existing == presented_b64,
                            None => v3.need_mldsa_pub,
                        };
                        if !key_ok {
                            Admit::Refused
                        } else if c.cancel.is_cancelled() {
                            Admit::Cancelled
                        } else if st.devices.confirm_v3(&key, Some(presented_b64), now_ms()) {
                            if let Some(h) = uplink.conns(&mut st).get_mut(&c.id) {
                                h.device = Some(key);
                                h.pending_key = None;
                            }
                            Admit::Ok
                        } else {
                            Admit::Refused
                        }
                    }
                }
            };
            match admit {
                Admit::Ok => {
                    c.ctx
                        .rt
                        .publish(LinkEvent::LinkDevice {
                            id: device_id(&key),
                            online: true,
                        })
                        .await;
                }
                Admit::Refused => {
                    c.close(CLOSE_REFUSED).await;
                    return None;
                }
                Admit::Cancelled => {
                    c.close(CLOSE_NORMAL).await;
                    return None;
                }
            }
        }
    } else if pending.is_none() {
        mark_online(c, &key, uplink).await;
    }

    let confirm_v2 = (!is_v3 && v2 && pending.is_none()).then_some(key);
    let session = match mode {
        0 => {
            run_api(
                c,
                &mut transport,
                &key,
                pending,
                !is_v3 && v2,
                !is_v3,
                deadline,
                uplink,
            )
            .await
        }
        1 => {
            run_acp(c, &mut transport, confirm_v2, !is_v3, deadline).await;
            true
        }
        3 => {
            run_desktop(c, &mut transport, confirm_v2, deadline).await;
            true
        }
        4 => {
            run_window(c, &mut transport, &key, confirm_v2, deadline).await;
            true
        }
        _ => {
            c.close(CLOSE_REFUSED).await;
            true
        }
    };
    session.then_some(key)
}

/// Mode 0 (31 §6.2): records are JSON-RPC requests into `raw_json_request`
/// on this conn's own clone of the dispatch `Methods`, whose extensions carry
/// the conn's [`RpcPeer`] (closed when this returns); a pairing conn enrols
/// the device on its first record. Waiting for `SetDispatch` counts against
/// the handshake deadline. Returns whether the conn became a session.
#[allow(clippy::too_many_arguments)]
async fn run_api(
    c: &mut Conn,
    transport: &mut TransportState,
    key: &[u8; 32],
    mut pending: Option<(PairHello, [u8; 32])>,
    v2: bool,
    enforce_first_deadline: bool,
    deadline: Instant,
    uplink: Uplink,
) -> bool {
    let mut session = pending.is_none();
    let mut confirm_v2 = v2 && pending.is_none();
    let (peer, _peer_guard) = RpcPeer::open_remote_device(*key);
    let methods = tokio::select! {
        _ = c.cancel.cancelled() => { c.close(CLOSE_NORMAL).await; return session }
        d = tokio::time::timeout_at(deadline, c.ctx.dispatch()) => match d {
            Ok(d) => Arc::new(peer_methods(&d.methods, peer)),
            Err(_) => { c.close(CLOSE_REFUSED).await; return session }
        },
    };
    let (resp_tx, mut resp_rx) = mpsc::channel::<Box<JsonRawValue>>(256);
    let inflight = Arc::new(tokio::sync::Semaphore::new(MAX_AUTH_INFLIGHT));
    let mut asm = Reassembler::with_limit(MAX_AUTH_MSG);
    let mut buf = vec![0u8; MAX_MSG];
    let mut first = enforce_first_deadline;
    let first_deadline = tokio::time::sleep_until(deadline);
    tokio::pin!(first_deadline);

    loop {
        tokio::select! {
            _ = c.cancel.cancelled() => { c.close(CLOSE_NORMAL).await; break }
            _ = &mut first_deadline, if first => { c.close(CLOSE_REFUSED).await; break }
            m = c.inbound.recv() => {
                let Some(bytes) = m else { break };
                let Ok(n) = transport.read_message(&bytes, &mut buf) else {
                    c.close(CLOSE_REFUSED).await;
                    break;
                };
                first = false;
                if let Some((hello, psk)) = pending.take() {
                    let ok = match uplink {
                        Uplink::Mesh => commit_mesh_pairing(c, key, hello, v2, false).await,
                        Uplink::Engine => commit_pairing(c, key, hello, psk, v2, false).await,
                    };
                    if !ok {
                        c.close(CLOSE_REFUSED).await;
                        break;
                    }
                    session = true;
                } else if confirm_v2 {
                    confirm_v2 = false;
                    c.ctx.lock().devices.confirm_v2(key, now_ms());
                }
                let text = match asm.push(&buf[..n]) {
                    Ok(Some(t)) => t,
                    Ok(None) => continue,
                    Err(_) => {
                        c.close(CLOSE_REFUSED).await;
                        break;
                    }
                };
                let permit = loop {
                    if let Ok(p) = inflight.clone().try_acquire_owned() {
                        break Some(p);
                    }
                    tokio::select! {
                        _ = c.cancel.cancelled() => { c.close(CLOSE_NORMAL).await; break None }
                        p = inflight.clone().acquire_owned() => break p.ok(),
                        r = resp_rx.recv() => {
                            let Some(raw) = r else { break None };
                            if !c.write_records(transport, raw.get().as_bytes(), &mut buf).await {
                                break None;
                            }
                        }
                    }
                };
                let Some(permit) = permit else { break };
                let (m, tx) = (methods.clone(), resp_tx.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    dispatch(m, text, tx).await;
                });
            }
            r = resp_rx.recv() => {
                let Some(raw) = r else { break };
                if !c.write_records(transport, raw.get().as_bytes(), &mut buf).await { break }
            }
        }
    }
    session
}

/// Methods a mode-2 conn may call. Document owners still check membership/role;
/// discovery neither joins a document nor extends the pre-join deadline.
pub use rpc_core::GUEST_METHODS;

/// A guest conn has this long after `IK` to be admitted to some document (59 §8.3).
const JOIN_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    method: Option<&'a str>,
    #[serde(borrow)]
    id: Option<&'a JsonRawValue>,
}

/// `Some(response)` when `text` is a request a guest may not make: `-32601` with the request's id.
/// Unparseable requests pass through — jsonrpsee answers those with its own parse error.
pub fn guest_gate(text: &[u8]) -> Option<Box<JsonRawValue>> {
    let env: Envelope<'_> = serde_json::from_slice(text).ok()?;
    let method = env.method?;
    if GUEST_METHODS.contains(&method) {
        return None;
    }
    let id = env.id.map_or("null", JsonRawValue::get);
    JsonRawValue::from_string(format!(
        r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32601,"message":"Method not found"}}}}"#
    ))
    .ok()
}

/// Mode 2 (59 §8.3): like [`run_api`] with a guest [`RpcPeer`] (static + handshake hash for the
/// join proof), [`guest_gate`] on every request, `CLOSE 3` when nothing admitted the static within
/// [`JOIN_DEADLINE`] or after [`rpc_core::Guest::MAX_REFUSALS`] refused member calls. Return visits need
/// no join: a member's first `doc_open`/`doc_subscribe` succeeds and marks the conn joined.
async fn run_guest(
    c: &mut Conn,
    transport: &mut TransportState,
    key: [u8; 32],
    handshake_hash: [u8; 32],
    deadline: Instant,
) {
    let (peer, _peer_guard) = RpcPeer::open_guest(key, handshake_hash);
    let guest = peer.clone();
    let methods = tokio::select! {
        _ = c.cancel.cancelled() => return c.close(CLOSE_NORMAL).await,
        d = tokio::time::timeout_at(deadline, c.ctx.dispatch()) => match d {
            Ok(d) => Arc::new(peer_methods(&d.methods, peer)),
            Err(_) => return c.close(CLOSE_REFUSED).await,
        },
    };
    let guest = guest.guest().expect("opened as guest");
    let (resp_tx, mut resp_rx) = mpsc::channel::<Box<JsonRawValue>>(256);
    let inflight = Arc::new(tokio::sync::Semaphore::new(MAX_GUEST_INFLIGHT));
    let mut asm = Reassembler::with_limit(MAX_GUEST_MSG);
    let mut buf = vec![0u8; MAX_MSG];
    let join_deadline = tokio::time::sleep_until(Instant::now() + JOIN_DEADLINE);
    tokio::pin!(join_deadline);

    loop {
        tokio::select! {
            _ = c.cancel.cancelled() => { c.close(CLOSE_NORMAL).await; break }
            _ = &mut join_deadline, if !guest.joined() => {
                tracing::debug!(conn = c.id, "guest did not join within {JOIN_DEADLINE:?}; refused");
                c.close(CLOSE_REFUSED).await;
                break
            }
            m = c.inbound.recv() => {
                let Some(bytes) = m else { break };
                let Ok(n) = transport.read_message(&bytes, &mut buf) else {
                    c.close(CLOSE_REFUSED).await;
                    break;
                };
                let text = match asm.push(&buf[..n]) {
                    Ok(Some(t)) => t,
                    Ok(None) => continue,
                    Err(_) => {
                        c.close(CLOSE_REFUSED).await;
                        break;
                    }
                };
                match guest_gate(&text) {
                    Some(refused) => {
                        if !c.write_records(transport, refused.get().as_bytes(), &mut buf).await {
                            break;
                        }
                    }
                    None => {
                        let permit = loop {
                            if let Ok(p) = inflight.clone().try_acquire_owned() {
                                break Some(p);
                            }
                            tokio::select! {
                                _ = c.cancel.cancelled() => { c.close(CLOSE_NORMAL).await; break None }
                                _ = &mut join_deadline, if !guest.joined() => {
                                    tracing::debug!(conn = c.id, "guest did not join within {JOIN_DEADLINE:?}; refused");
                                    c.close(CLOSE_REFUSED).await;
                                    break None
                                }
                                p = inflight.clone().acquire_owned() => break p.ok(),
                                r = resp_rx.recv() => {
                                    let Some(raw) = r else { break None };
                                    if !c.write_records(transport, raw.get().as_bytes(), &mut buf).await {
                                        break None;
                                    }
                                }
                            }
                        };
                        let Some(permit) = permit else { break };
                        let (m, tx) = (methods.clone(), resp_tx.clone());
                        tokio::spawn(async move {
                            let _permit = permit;
                            dispatch(m, text, tx).await;
                        });
                    }
                }
            }
            r = resp_rx.recv() => {
                let Some(raw) = r else { break };
                if !c.write_records(transport, raw.get().as_bytes(), &mut buf).await { break }
                if guest.exhausted() {
                    tracing::debug!(conn = c.id, "guest refused {} times; closed", rpc_core::Guest::MAX_REFUSALS);
                    c.close(CLOSE_REFUSED).await;
                    break;
                }
            }
        }
    }
}

/// Mode 1 (32 §4.3): hand a [`RecordChannel`] to the ACP agent half and pump
/// records both ways until cancel, relay EOF or the ACP future drops either
/// half. Waiting for `SetDispatch` counts against the handshake deadline.
async fn run_acp(
    c: &mut Conn,
    transport: &mut TransportState,
    mut confirm_v2: Option<[u8; 32]>,
    enforce_first_deadline: bool,
    deadline: Instant,
) {
    let acp = tokio::select! {
        _ = c.cancel.cancelled() => return c.close(CLOSE_NORMAL).await,
        d = tokio::time::timeout_at(deadline, c.ctx.dispatch()) => match d {
            Ok(d) => d.acp.clone(),
            Err(_) => return c.close(CLOSE_REFUSED).await,
        },
    };
    let (in_tx, inbound) = mpsc::channel::<Vec<u8>>(256);
    let (outbound, mut out_rx) = mpsc::channel::<Vec<u8>>(256);
    tokio::spawn(acp(c.ctx.rt.clone(), RecordChannel { inbound, outbound }));

    let mut asm = Reassembler::default();
    let mut buf = vec![0u8; MAX_MSG];
    let mut first = enforce_first_deadline;
    let first_deadline = tokio::time::sleep_until(deadline);
    tokio::pin!(first_deadline);

    loop {
        tokio::select! {
            _ = c.cancel.cancelled() => { c.close(CLOSE_NORMAL).await; break }
            _ = &mut first_deadline, if first => { c.close(CLOSE_REFUSED).await; break }
            m = c.inbound.recv() => {
                let Some(bytes) = m else { break };
                let Ok(n) = transport.read_message(&bytes, &mut buf) else {
                    c.close(CLOSE_REFUSED).await;
                    break;
                };
                first = false;
                if let Some(k) = confirm_v2.take() {
                    c.ctx.lock().devices.confirm_v2(&k, now_ms());
                }
                match asm.push(&buf[..n]) {
                    Ok(Some(rec)) => {
                        if in_tx.send(rec).await.is_err() {
                            c.close(CLOSE_NORMAL).await;
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        c.close(CLOSE_REFUSED).await;
                        break;
                    }
                }
            }
            r = out_rx.recv() => {
                let Some(text) = r else { c.close(CLOSE_NORMAL).await; break };
                if !c.write_records(transport, &text, &mut buf).await { break }
            }
        }
    }
}

/// First record payload for a mode-3 (desktop) conn.
#[derive(Deserialize)]
struct DesktopOpenRequest {
    #[serde(default)]
    engine: Option<String>,
}

/// Ack record sent back on a mode-3 (desktop) conn before binary RFB pumping begins.
#[derive(Serialize)]
#[serde(untagged)]
enum DesktopOpenAck<'a> {
    Ok { ok: bool },
    Error { error: &'a str },
}

/// Maximum size of the mode-3 open request JSON record (64 KiB).
const MAX_DESKTOP_OPEN: usize = 64 * 1024;
/// Maximum time to open the desktop stream and complete the websockify WS upgrade.
const DESKTOP_OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// Mode 3: remote watchable desktop tunnel for authenticated sessions only.
/// Reads one JSON open request `{"engine": Option<String>}` before `deadline`,
/// opens the local or paired-mesh desktop stream, upgrades it to a binary
/// WebSocket against `ws://127.0.0.1/websockify`, replies `{"ok":true}` (or
/// `{"error":"..."}` and closes normally on failure), then pumps binary frames
/// both ways.
async fn run_desktop(
    c: &mut Conn,
    transport: &mut TransportState,
    confirm_v2: Option<[u8; 32]>,
    deadline: Instant,
) {
    let rt = c.ctx.rt.clone();
    run_desktop_with(c, transport, confirm_v2, deadline, move |engine| {
        let rt = rt.clone();
        async move { agent::rpc_engine::open_desktop_stream(&rt, engine.as_deref()).await }
    })
    .await;
}

async fn run_desktop_with<F, Fut>(
    c: &mut Conn,
    transport: &mut TransportState,
    mut confirm_v2: Option<[u8; 32]>,
    deadline: Instant,
    open_stream: F,
) where
    F: FnOnce(Option<String>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Box<dyn replica::ByteStream>>>,
{
    let mut asm = Reassembler::with_limit(MAX_DESKTOP_OPEN);
    let mut buf = vec![0u8; MAX_MSG];
    let first_deadline = tokio::time::sleep_until(deadline);
    tokio::pin!(first_deadline);

    let open_bytes = loop {
        tokio::select! {
            _ = c.cancel.cancelled() => {
                c.close(CLOSE_NORMAL).await;
                return;
            }
            _ = &mut first_deadline => {
                c.close(CLOSE_REFUSED).await;
                return;
            }
            m = c.inbound.recv() => {
                let Some(bytes) = m else { return };
                let Ok(n) = transport.read_message(&bytes, &mut buf) else {
                    c.close(CLOSE_REFUSED).await;
                    return;
                };
                if let Some(k) = confirm_v2.take() {
                    c.ctx.lock().devices.confirm_v2(&k, now_ms());
                }
                match asm.push(&buf[..n]) {
                    Ok(Some(msg)) => break msg,
                    Ok(None) => continue,
                    Err(_) => {
                        c.close(CLOSE_REFUSED).await;
                        return;
                    }
                }
            }
        }
    };

    let req: DesktopOpenRequest = match serde_json::from_slice(&open_bytes) {
        Ok(r) => r,
        Err(e) => {
            send_desktop_error(
                c,
                transport,
                &mut buf,
                &format!("invalid desktop request: {e}"),
            )
            .await;
            return;
        }
    };

    let connect_fut = async move {
        let stream = open_stream(req.engine).await?;
        let mut ws_req = "ws://127.0.0.1/websockify"
            .into_client_request()
            .map_err(|e| anyhow::anyhow!("desktop ws request: {e}"))?;
        ws_req
            .headers_mut()
            .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("binary"));
        let (ws, _resp) = tokio_tungstenite::client_async(ws_req, stream)
            .await
            .map_err(|e| anyhow::anyhow!("desktop websocket handshake: {e}"))?;
        anyhow::Ok(ws)
    };

    let ws = tokio::select! {
        _ = c.cancel.cancelled() => {
            c.close(CLOSE_NORMAL).await;
            return;
        }
        res = tokio::time::timeout(DESKTOP_OPEN_TIMEOUT, connect_fut) => match res {
            Ok(Ok(ws)) => ws,
            Ok(Err(e)) => {
                send_desktop_error(c, transport, &mut buf, &e.to_string()).await;
                return;
            }
            Err(_) => {
                send_desktop_error(c, transport, &mut buf, "timed out connecting to desktop").await;
                return;
            }
        },
    };

    let ok_json = serde_json::to_vec(&DesktopOpenAck::Ok { ok: true }).expect("static ack");
    if !c.write_records(transport, &ok_json, &mut buf).await {
        return;
    }

    let (mut ws_tx, mut ws_rx) = ws.split();
    let mut asm = Reassembler::with_limit(MAX_AUTH_MSG);

    loop {
        tokio::select! {
            _ = c.cancel.cancelled() => {
                let _ = ws_tx.close().await;
                c.close(CLOSE_NORMAL).await;
                break;
            }
            m = c.inbound.recv() => {
                let Some(bytes) = m else {
                    let _ = ws_tx.close().await;
                    break;
                };
                let Ok(n) = transport.read_message(&bytes, &mut buf) else {
                    let _ = ws_tx.close().await;
                    c.close(CLOSE_REFUSED).await;
                    break;
                };
                match asm.push(&buf[..n]) {
                    Ok(Some(msg)) => {
                        if ws_tx.send(Message::Binary(msg.into())).await.is_err() {
                            c.close(CLOSE_NORMAL).await;
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        let _ = ws_tx.close().await;
                        c.close(CLOSE_REFUSED).await;
                        break;
                    }
                }
            }
            ws_msg = ws_rx.next() => {
                match ws_msg {
                    Some(Ok(Message::Binary(data))) => {
                        if !c.write_records(transport, &data, &mut buf).await {
                            let _ = ws_tx.close().await;
                            break;
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        match base64::engine::general_purpose::STANDARD.decode(text.as_bytes()) {
                            Ok(data) => {
                                if !c.write_records(transport, &data, &mut buf).await {
                                    let _ = ws_tx.close().await;
                                    break;
                                }
                            }
                            Err(e) => {
                                tracing::debug!(conn = c.id, error = %e, "desktop ws text frame not valid base64");
                                let _ = ws_tx.close().await;
                                c.close(CLOSE_NORMAL).await;
                                break;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        if ws_tx.send(Message::Pong(p)).await.is_err() {
                            c.close(CLOSE_NORMAL).await;
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                        c.close(CLOSE_NORMAL).await;
                        break;
                    }
                }
            }
        }
    }
}

async fn send_desktop_error(c: &Conn, transport: &mut TransportState, buf: &mut [u8], error: &str) {
    let payload = serde_json::to_vec(&DesktopOpenAck::Error { error }).expect("ack serializes");
    let _ = c.write_records(transport, &payload, buf).await;
    c.close(CLOSE_NORMAL).await;
}

/// Maximum size of the Mode 4 / `ALPN_WINDOW` open request JSON record (64 KiB, 240 §3.7).
const MAX_WINDOW_OPEN: usize = 64 * 1024;
/// Maximum size of a Stream-0 JSON control message on `ALPN_WINDOW` (256 KiB).
#[cfg(not(target_os = "ios"))]
const MAX_WINDOW_CTRL: usize = 256 * 1024;
/// Maximum size of one reassembled 32-byte-framed binary window message (`32 B + 8 MiB`).
const MAX_WINDOW_FRAME: usize = winstream::HEADER_LEN + winstream::MAX_PAYLOAD_BYTES;
/// Maximum queued non-droppable control/metadata frames in [`WindowSendQueue`].
const MAX_WINDOW_CONTROL_FRAMES: usize = 64;
/// Maximum time to open a local or remote mesh window stream before returning an error ack.
const WINDOW_OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// Bounded outbound frame queue enforcing `winstream::MAX_QUEUED_FRAMES` (3) before Noise
/// encryption (Mode 4) and QUIC uni-stream writes (`ALPN_WINDOW`) (240 §3.6, §3.7).
///
/// Non-droppable frames (`VideoConfig`, `Geometry`, `Closed`, `Error`, `ClientControl`) are
/// coalesced (`Geometry` and superseded `VideoConfig`) and bounded by `MAX_WINDOW_CONTROL_FRAMES`
/// so a stalled consumer cannot cause unbounded memory growth. On media overflow, queued
/// `VideoDelta` frames are shed first and trailing deltas of the broken GOP are dropped until
/// a fresh `VideoKey` (or `JpegFrame`) arrives; the first drop of an episode returns `true` so
/// the caller immediately triggers `ClientControlMsg::RequestIdr`.
#[derive(Default)]
struct WindowSendQueue {
    frames: VecDeque<winstream::Frame>,
    video_count: usize,
    awaiting_key: bool,
    idr_requested: bool,
}

impl WindowSendQueue {
    fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    fn control_count(&self) -> usize {
        self.frames
            .iter()
            .filter(|f| f.header.frame_type.is_non_droppable())
            .count()
    }

    fn take_idr_trigger(&mut self) -> bool {
        if self.idr_requested {
            false
        } else {
            self.idr_requested = true;
            true
        }
    }

    /// Push one outbound frame. Returns `true` when backpressure dropped delta frame(s) and
    /// the caller should trigger an immediate IDR keyframe (and reset the active QUIC GOP
    /// uni stream on `ALPN_WINDOW`).
    fn push(&mut self, frame: winstream::Frame) -> bool {
        if frame.header.frame_type.is_non_droppable() {
            match frame.header.frame_type {
                winstream::FrameType::Geometry => {
                    // Coalesce superseded geometry updates; only the latest matters.
                    self.frames
                        .retain(|f| f.header.frame_type != winstream::FrameType::Geometry);
                }
                winstream::FrameType::VideoConfig => {
                    // Coalesce any earlier VideoConfig that has no subsequent media frame
                    // depending on it.
                    let last_media_idx = self
                        .frames
                        .iter()
                        .rposition(|f| !f.header.frame_type.is_non_droppable());
                    let mut idx = 0usize;
                    self.frames.retain(|f| {
                        let keep = if f.header.frame_type == winstream::FrameType::VideoConfig {
                            last_media_idx.is_some_and(|m| idx < m)
                        } else {
                            true
                        };
                        idx += 1;
                        keep
                    });
                }
                _ => {}
            }

            while self.control_count() >= MAX_WINDOW_CONTROL_FRAMES {
                let evict_pos = self
                    .frames
                    .iter()
                    .position(|f| {
                        f.header.frame_type.is_non_droppable()
                            && !matches!(
                                f.header.frame_type,
                                winstream::FrameType::Closed | winstream::FrameType::VideoConfig
                            )
                    })
                    .or_else(|| {
                        self.frames.iter().position(|f| {
                            f.header.frame_type.is_non_droppable()
                                && f.header.frame_type != winstream::FrameType::Closed
                        })
                    })
                    .or_else(|| {
                        self.frames
                            .iter()
                            .position(|f| f.header.frame_type.is_non_droppable())
                    });
                let Some(pos) = evict_pos else {
                    break;
                };
                if frame.header.frame_type == winstream::FrameType::Closed
                    && self.frames[pos].header.frame_type == winstream::FrameType::Closed
                {
                    // Queue is already full of Closed frames; drop duplicate Closed.
                    return false;
                }
                self.frames.remove(pos);
            }

            self.frames.push_back(frame);
            return false;
        }
        match frame.header.frame_type {
            winstream::FrameType::VideoDelta => {
                if self.awaiting_key {
                    return self.take_idr_trigger();
                }
                if self.video_count >= winstream::MAX_QUEUED_FRAMES {
                    self.drop_queued_deltas();
                    self.awaiting_key = true;
                    return self.take_idr_trigger();
                }
                self.frames.push_back(frame);
                self.video_count += 1;
                false
            }
            winstream::FrameType::VideoKey => {
                self.awaiting_key = false;
                self.idr_requested = false;
                while self.video_count >= winstream::MAX_QUEUED_FRAMES {
                    if !self.drop_oldest_droppable() {
                        break;
                    }
                }
                self.frames.push_back(frame);
                self.video_count += 1;
                false
            }
            winstream::FrameType::JpegFrame => {
                self.awaiting_key = false;
                self.idr_requested = false;
                while self.video_count >= winstream::MAX_QUEUED_FRAMES {
                    if !self.drop_oldest_droppable() {
                        break;
                    }
                }
                self.frames.push_back(frame);
                self.video_count += 1;
                false
            }
            _ => {
                self.frames.push_back(frame);
                false
            }
        }
    }

    fn pop(&mut self) -> Option<winstream::Frame> {
        let frame = self.frames.pop_front()?;
        if !frame.header.frame_type.is_non_droppable() {
            self.video_count = self.video_count.saturating_sub(1);
        }
        Some(frame)
    }

    fn drop_queued_deltas(&mut self) {
        let mut dropped = 0usize;
        self.frames.retain(|f| {
            let is_delta = f.header.frame_type.is_video_delta();
            if is_delta {
                dropped += 1;
            }
            !is_delta
        });
        self.video_count = self.video_count.saturating_sub(dropped);
    }

    fn drop_oldest_droppable(&mut self) -> bool {
        if let Some(pos) = self
            .frames
            .iter()
            .position(|f| f.header.frame_type.is_video_delta())
        {
            self.frames.remove(pos);
            self.video_count = self.video_count.saturating_sub(1);
            return true;
        }
        if let Some(pos) = self
            .frames
            .iter()
            .position(|f| !f.header.frame_type.is_non_droppable())
        {
            self.frames.remove(pos);
            self.video_count = self.video_count.saturating_sub(1);
            return true;
        }
        false
    }
}

/// Mode 4 (240 §3.7): live native window pane stream for authenticated owner sessions only
/// (guests are rejected before `msg2` in [`respond`]).
///
/// Reads one JSON [`winstream::WindowOpenReq`] record before `deadline`, resolves the
/// [`winstream::WindowBridge`] registered on `c.ctx.rt` via [`winstream::WindowBridgeSlot`],
/// replies with [`winstream::WindowOpenAck`] (`{"ok":true,"reply":...}` or `{"error":"..."}`),
/// then pumps 32-byte-framed binary packets both ways inside Noise records while enforcing a
/// 3-frame bounded outbound queue before Noise encryption.
async fn run_window(
    c: &mut Conn,
    transport: &mut TransportState,
    key: &[u8; 32],
    confirm_v2: Option<[u8; 32]>,
    deadline: Instant,
) {
    let rt = c.ctx.rt.clone();
    let dev = device_id(key);
    run_window_with(c, transport, confirm_v2, deadline, move |req| {
        let rt = rt.clone();
        async move {
            let Some(bridge) = rt.extension(winstream::WindowBridgeSlot::default).get() else {
                return Err("live native window panes are unavailable on this engine".to_owned());
            };
            tracing::debug!(device = %dev, window_id = %req.window_id, "link mode 4: opening window stream");
            bridge
                .open_remote_window(req)
                .await
                .map_err(|e| e.to_string())
        }
    })
    .await;
}

async fn run_window_with<F, Fut>(
    c: &mut Conn,
    transport: &mut TransportState,
    mut confirm_v2: Option<[u8; 32]>,
    deadline: Instant,
    open_window: F,
) where
    F: FnOnce(winstream::WindowOpenReq) -> Fut,
    Fut: std::future::Future<Output = Result<winstream::BridgedWindowStream, String>>,
{
    let mut asm = Reassembler::with_limit(MAX_WINDOW_OPEN);
    let mut buf = vec![0u8; MAX_MSG];
    let first_deadline = tokio::time::sleep_until(deadline);
    tokio::pin!(first_deadline);

    let open_bytes = loop {
        tokio::select! {
            _ = c.cancel.cancelled() => {
                c.close(CLOSE_NORMAL).await;
                return;
            }
            _ = &mut first_deadline => {
                c.close(CLOSE_REFUSED).await;
                return;
            }
            m = c.inbound.recv() => {
                let Some(bytes) = m else { return };
                let Ok(n) = transport.read_message(&bytes, &mut buf) else {
                    c.close(CLOSE_REFUSED).await;
                    return;
                };
                if let Some(k) = confirm_v2.take() {
                    c.ctx.lock().devices.confirm_v2(&k, now_ms());
                }
                match asm.push(&buf[..n]) {
                    Ok(Some(msg)) => break msg,
                    Ok(None) => continue,
                    Err(_) => {
                        c.close(CLOSE_REFUSED).await;
                        return;
                    }
                }
            }
        }
    };

    let req: winstream::WindowOpenReq = match serde_json::from_slice(&open_bytes) {
        Ok(r) => r,
        Err(e) => {
            send_window_error(
                c,
                transport,
                &mut buf,
                &format!("invalid window request: {e}"),
            )
            .await;
            return;
        }
    };

    let mut stream = tokio::select! {
        _ = c.cancel.cancelled() => {
            c.close(CLOSE_NORMAL).await;
            return;
        }
        res = tokio::time::timeout(WINDOW_OPEN_TIMEOUT, open_window(req)) => match res {
            Ok(Ok(stream)) => stream,
            Ok(Err(msg)) => {
                send_window_error(c, transport, &mut buf, &msg).await;
                return;
            }
            Err(_) => {
                send_window_error(c, transport, &mut buf, "timed out opening window stream").await;
                return;
            }
        },
    };

    let ack = winstream::WindowOpenAck::ok(stream.reply);
    let ok_json = serde_json::to_vec(&ack).expect("WindowOpenAck serializes");
    if !c.write_records(transport, &ok_json, &mut buf).await {
        return;
    }

    let mut asm = Reassembler::with_limit(MAX_WINDOW_FRAME);
    let mut queue = WindowSendQueue::default();
    let mut in_flight: Option<(Bytes, usize)> = None;
    let mut outbound_closed = false;

    loop {
        if outbound_closed && in_flight.is_none() && queue.is_empty() {
            c.close(CLOSE_NORMAL).await;
            break;
        }
        let has_pending_send = in_flight.is_some() || !queue.is_empty();
        tokio::select! {
            biased;
            _ = c.cancel.cancelled() => {
                c.close(CLOSE_NORMAL).await;
                break;
            }
            // Drain outbound stream continuously even while `c.out` is backpressured so the
            // 3-frame bounded queue sheds stale deltas before Noise encryption.
            f = stream.outbound.recv(), if !outbound_closed => match f {
                Some(frame) => {
                    if queue.push(frame)
                        && let Ok(idr) = winstream::Frame::client_control(&winstream::ClientControlMsg::RequestIdr)
                    {
                        let _ = stream.inbound.try_send(idr);
                    }
                }
                None => {
                    outbound_closed = true;
                }
            },
            m = c.inbound.recv() => {
                let Some(bytes) = m else { break };
                let Ok(n) = transport.read_message(&bytes, &mut buf) else {
                    c.close(CLOSE_REFUSED).await;
                    break;
                };
                match asm.push(&buf[..n]) {
                    Ok(Some(msg)) => match winstream::Frame::decode_bytes(Bytes::from(msg)) {
                        Ok(frame) => {
                            if stream.inbound.send(frame).await.is_err() {
                                c.close(CLOSE_NORMAL).await;
                                break;
                            }
                        }
                        Err(e) => {
                            tracing::debug!(conn = c.id, error = %e, "mode 4: invalid binary window frame");
                            c.close(CLOSE_REFUSED).await;
                            break;
                        }
                    },
                    Ok(None) => {}
                    Err(_) => {
                        c.close(CLOSE_REFUSED).await;
                        break;
                    }
                }
            }
            permit = c.out.reserve(), if has_pending_send => {
                let Ok(permit) = permit else { break };
                // Drain any immediately ready burst before picking the next frame so
                // backpressure shedding sees all queued frames up front.
                if !outbound_closed {
                    loop {
                        match stream.outbound.try_recv() {
                            Ok(frame) => {
                                if queue.push(frame)
                                    && let Ok(idr) = winstream::Frame::client_control(&winstream::ClientControlMsg::RequestIdr)
                                {
                                    let _ = stream.inbound.try_send(idr);
                                }
                            }
                            Err(mpsc::error::TryRecvError::Empty) => break,
                            Err(mpsc::error::TryRecvError::Disconnected) => {
                                outbound_closed = true;
                                break;
                            }
                        }
                    }
                }
                if in_flight.is_none()
                    && let Some(next_frame) = queue.pop()
                {
                    in_flight = Some((next_frame.encode(), 0));
                }
                let Some((encoded, offset)) = in_flight.take() else {
                    continue;
                };
                let end = (offset + MAX_CHUNK).min(encoded.len());
                let fin = end == encoded.len();
                let mut rec = Vec::with_capacity(1 + (end - offset));
                rec.push(u8::from(fin));
                rec.extend_from_slice(&encoded[offset..end]);
                let Ok(n) = transport.write_message(&rec, &mut buf) else {
                    break;
                };
                permit.send(uplink::frame(uplink::OP_DATA, c.id, &buf[..n]));
                if !fin {
                    in_flight = Some((encoded, end));
                }
            }
        }
    }
}

async fn send_window_error(c: &Conn, transport: &mut TransportState, buf: &mut [u8], error: &str) {
    let payload = serde_json::to_vec(&winstream::WindowOpenAck::err(error))
        .expect("WindowOpenAck::err serializes");
    let _ = c.write_records(transport, &payload, buf).await;
    c.close(CLOSE_NORMAL).await;
}

/// 240 §3.7: Build the [`mesh::WindowAlpn`] handler serving `theuth/window/1`
/// (`replica::ALPN_WINDOW`) through [`winstream::WindowBridgeSlot`] on `rt.extension`.
///
/// Wire protocol on each dedicated paired-peer QUIC connection:
/// - **Stream 0 (client-opened bidi):** `u32 BE` length-prefixed JSON `WindowOpenReq` →
///   `WindowOpenAck`, followed by ongoing `ClientControlMsg` (client → server) and
///   `ServerControlMsg` (`Geometry` / `Closed` / `Error`, server → client).
/// - **Uni streams (server-opened, 1 per GOP):** raw 32-byte-framed binary packets for one
///   `gop_id` (optional `VideoConfig` → `VideoKey` → `VideoDelta`…, or `JpegFrame`). On a
///   new GOP or 3-frame bounded queue overflow, resets the previous uni stream with
///   `SendStream::reset(0u32.into())` and opens a fresh uni stream for the new IDR.
#[cfg(not(target_os = "ios"))]
pub fn window_alpn_handler(rt: runtime::Runtime) -> Arc<dyn mesh::WindowAlpn> {
    Arc::new(BridgeWindowAlpn { rt })
}

#[cfg(not(target_os = "ios"))]
struct BridgeWindowAlpn {
    rt: runtime::Runtime,
}

#[cfg(not(target_os = "ios"))]
impl mesh::WindowAlpn for BridgeWindowAlpn {
    fn accept(
        &self,
        peer: replica::PeerId,
        conn: mesh::iroh::endpoint::Connection,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let rt = self.rt.clone();
        Box::pin(async move {
            serve_window_alpn(rt, peer, conn).await;
        })
    }
}

#[cfg(not(target_os = "ios"))]
async fn write_be_json<T: Serialize>(
    send: &mut mesh::iroh::endpoint::SendStream,
    value: &T,
) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    let len = u32::try_from(bytes.len())?;
    send.write_all(&len.to_be_bytes()).await?;
    send.write_all(&bytes).await?;
    Ok(())
}

#[cfg(not(target_os = "ios"))]
async fn read_be_json<T: serde::de::DeserializeOwned>(
    recv: &mut mesh::iroh::endpoint::RecvStream,
    max_len: usize,
) -> anyhow::Result<Option<T>> {
    let mut len_buf = [0u8; 4];
    match recv.read_exact(&mut len_buf).await {
        Ok(()) => {}
        Err(mesh::iroh::endpoint::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    anyhow::ensure!(len <= max_len, "control frame {len} exceeds max {max_len}");
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

#[cfg(not(target_os = "ios"))]
async fn serve_window_alpn(
    rt: runtime::Runtime,
    peer: replica::PeerId,
    conn: mesh::iroh::endpoint::Connection,
) {
    let Ok(Ok((mut ctrl_send, mut ctrl_recv))) =
        tokio::time::timeout(HANDSHAKE_DEADLINE, conn.accept_bi()).await
    else {
        conn.close(0u32.into(), b"missing control stream");
        return;
    };

    let req: winstream::WindowOpenReq = match tokio::time::timeout(
        HANDSHAKE_DEADLINE,
        read_be_json(&mut ctrl_recv, MAX_WINDOW_OPEN),
    )
    .await
    {
        Ok(Ok(Some(req))) => req,
        Ok(Ok(None)) => return,
        Ok(Err(e)) => {
            let _ = write_be_json(
                &mut ctrl_send,
                &winstream::WindowOpenAck::err(format!("invalid window request: {e}")),
            )
            .await;
            let _ = ctrl_send.finish();
            return;
        }
        Err(_) => {
            conn.close(0u32.into(), b"handshake timeout");
            return;
        }
    };

    let Some(bridge) = rt.extension(winstream::WindowBridgeSlot::default).get() else {
        let _ = write_be_json(
            &mut ctrl_send,
            &winstream::WindowOpenAck::err(
                "live native window panes are unavailable on this engine",
            ),
        )
        .await;
        let _ = ctrl_send.finish();
        return;
    };

    let stream =
        match tokio::time::timeout(WINDOW_OPEN_TIMEOUT, bridge.open_remote_window(req)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                let _ = write_be_json(
                    &mut ctrl_send,
                    &winstream::WindowOpenAck::err(e.to_string()),
                )
                .await;
                let _ = ctrl_send.finish();
                return;
            }
            Err(_) => {
                let _ = write_be_json(
                    &mut ctrl_send,
                    &winstream::WindowOpenAck::err("timed out opening window stream"),
                )
                .await;
                let _ = ctrl_send.finish();
                return;
            }
        };

    if !matches!(
        tokio::time::timeout(
            HANDSHAKE_DEADLINE,
            write_be_json(&mut ctrl_send, &winstream::WindowOpenAck::ok(stream.reply)),
        )
        .await,
        Ok(Ok(()))
    ) {
        return;
    }

    tracing::debug!(%peer, "mesh ALPN_WINDOW: stream opened");

    let cancel = rt.shutdown.child_token();
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<winstream::ServerControlMsg>(64);
    let queue = Arc::new(std::sync::Mutex::new(WindowSendQueue::default()));
    let frame_notify = Arc::new(tokio::sync::Notify::new());
    let (drop_tx, mut drop_rx) = tokio::sync::watch::channel(0u64);
    let (done_tx, mut done_rx) = tokio::sync::watch::channel(false);

    // Task 1: client control messages from bidi Stream 0 → `stream.inbound`.
    let in_tx = stream.inbound.clone();
    let cancel_in = cancel.clone();
    let ctrl_reader = tokio::spawn(async move {
        loop {
            let next = tokio::select! {
                _ = cancel_in.cancelled() => break,
                r = read_be_json::<winstream::ClientControlMsg>(&mut ctrl_recv, MAX_WINDOW_CTRL) => r,
            };
            match next {
                Ok(Some(msg)) => {
                    if let Ok(frame) = winstream::Frame::client_control(&msg)
                        && in_tx.send(frame).await.is_err()
                    {
                        break;
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
        cancel_in.cancel();
    });

    // Task 2: server control messages (`Geometry`/`Closed`/`Error`) → bidi Stream 0.
    let cancel_ctrl = cancel.clone();
    let ctrl_writer = tokio::spawn(async move {
        loop {
            let msg = tokio::select! {
                _ = cancel_ctrl.cancelled() => break,
                m = ctrl_rx.recv() => m,
            };
            let Some(msg) = msg else { break };
            if write_be_json(&mut ctrl_send, &msg).await.is_err() {
                cancel_ctrl.cancel();
                break;
            }
        }
        let _ = ctrl_send.finish();
    });

    // Task 3: drain `stream.outbound` continuously so backpressure drops deltas and resets
    // any stalled GOP uni stream immediately.
    let mut outbound = stream.outbound;
    let idr_tx = stream.inbound;
    let q_in = queue.clone();
    let notify_in = frame_notify.clone();
    let cancel_out = cancel.clone();
    let intake = tokio::spawn(async move {
        loop {
            let frame = tokio::select! {
                _ = cancel_out.cancelled() => break,
                f = outbound.recv() => f,
            };
            let Some(frame) = frame else { break };
            match frame.header.frame_type {
                winstream::FrameType::Geometry => {
                    if let Ok(g) =
                        serde_json::from_slice::<winstream::GeometryPayload>(&frame.payload)
                        && ctrl_tx
                            .send(winstream::ServerControlMsg::Geometry(g))
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                winstream::FrameType::Closed => {
                    if let Ok(cl) =
                        serde_json::from_slice::<winstream::ClosedPayload>(&frame.payload)
                    {
                        let _ = ctrl_tx.send(winstream::ServerControlMsg::Closed(cl)).await;
                    }
                    break;
                }
                winstream::FrameType::Error => {
                    if let Ok(err) =
                        serde_json::from_slice::<winstream::ErrorPayload>(&frame.payload)
                        && ctrl_tx
                            .send(winstream::ServerControlMsg::Error(err))
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                winstream::FrameType::VideoConfig
                | winstream::FrameType::VideoKey
                | winstream::FrameType::VideoDelta
                | winstream::FrameType::JpegFrame => {
                    let dropped = q_in.lock().unwrap_or_else(|p| p.into_inner()).push(frame);
                    if dropped {
                        drop_tx.send_modify(|g| *g = g.wrapping_add(1));
                        if let Ok(idr) = winstream::Frame::client_control(
                            &winstream::ClientControlMsg::RequestIdr,
                        ) {
                            let _ = idr_tx.try_send(idr);
                        }
                    }
                    notify_in.notify_one();
                }
                winstream::FrameType::ClientControl => {}
            }
        }
        let _ = done_tx.send(true);
        notify_in.notify_one();
    });

    // Task 4 (inline): uni-stream-per-GOP writer; resets stalled/superseded GOP streams.
    struct ActiveUni {
        gop_id: u32,
        has_key: bool,
        send: mesh::iroh::endpoint::SendStream,
    }
    let mut active_uni: Option<ActiveUni> = None;

    loop {
        if cancel.is_cancelled() {
            if let Some(mut uni) = active_uni.take() {
                let _ = uni.send.reset(0u32.into());
            }
            break;
        }
        if drop_rx.has_changed().unwrap_or(false) {
            let _ = drop_rx.borrow_and_update();
            if let Some(mut uni) = active_uni.take() {
                let _ = uni.send.reset(0u32.into());
            }
        }
        let next = queue.lock().unwrap_or_else(|p| p.into_inner()).pop();
        let Some(frame) = next else {
            if *done_rx.borrow() {
                if let Some(mut uni) = active_uni.take() {
                    let _ = uni.send.finish();
                }
                break;
            }
            tokio::select! {
                _ = cancel.cancelled() => continue,
                _ = drop_rx.changed() => continue,
                _ = done_rx.changed() => continue,
                _ = frame_notify.notified() => continue,
            }
        };

        let ftype = frame.header.frame_type;
        let gop_id = frame.header.gop_id;

        // Open a fresh uni stream per GOP (resetting the previous uni stream on switch).
        let need_new_uni = match (&active_uni, ftype) {
            (None, _) => true,
            (Some(u), winstream::FrameType::VideoConfig | winstream::FrameType::VideoKey) => {
                u.has_key
            }
            (Some(u), winstream::FrameType::JpegFrame) => u.gop_id != gop_id,
            (Some(u), winstream::FrameType::VideoDelta) => u.gop_id != gop_id && u.has_key,
            _ => false,
        };
        if need_new_uni {
            if let Some(mut prev) = active_uni.take() {
                let _ = prev.send.reset(0u32.into());
            }
            let Ok(send) = conn.open_uni().await else {
                cancel.cancel();
                break;
            };
            active_uni = Some(ActiveUni {
                gop_id,
                has_key: matches!(
                    ftype,
                    winstream::FrameType::VideoKey | winstream::FrameType::JpegFrame
                ),
                send,
            });
        } else if let Some(u) = active_uni.as_mut()
            && ftype == winstream::FrameType::VideoKey
        {
            u.gop_id = gop_id;
            u.has_key = true;
        }

        let encoded = frame.encode();
        let Some(uni) = active_uni.as_mut() else {
            continue;
        };
        let write_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                if let Some(mut u) = active_uni.take() {
                    let _ = u.send.reset(0u32.into());
                }
                break;
            }
            Ok(()) = drop_rx.changed() => {
                let _ = drop_rx.borrow_and_update();
                if let Some(mut u) = active_uni.take() {
                    let _ = u.send.reset(0u32.into());
                }
                continue;
            }
            res = uni.send.write_all(&encoded) => res,
        };
        if write_res.is_err() {
            cancel.cancel();
            break;
        }
    }

    // Wait briefly for intake and control writer so any final `Closed` control frame flushes.
    let _ = intake.await;
    let _ = ctrl_writer.await;
    ctrl_reader.abort();
}

async fn mark_online(c: &Conn, key: &[u8; 32], uplink: Uplink) {
    {
        let mut st = c.ctx.lock();
        if let Some(h) = uplink.conns(&mut st).get_mut(&c.id) {
            h.device = Some(*key);
            h.pending_key = None;
        }
    }
    c.ctx
        .rt
        .publish(LinkEvent::LinkDevice {
            id: device_id(key),
            online: true,
        })
        .await;
}

/// The engine path's commit: first transport record decrypted under the PSK —
/// enrol the device, consume the pairing. `false` when the pairing this
/// handshake used is gone (cancelled, expired or replaced).
async fn commit_pairing(
    c: &Conn,
    key: &[u8; 32],
    hello: PairHello,
    psk: [u8; 32],
    v2: bool,
    v3: bool,
) -> bool {
    let row = {
        let mut st = c.ctx.lock();
        let same = st.live_pairing().is_some_and(|p| p.secret == psk);
        if !same || st.devices.len() >= st.cfg.max_devices {
            return false;
        }
        st.pairing = None;
        let mlkem_pub = hello
            .mlkem_pub
            .as_deref()
            .and_then(|s| decode_mlkem_pub(s).map(|_| s.to_owned()));
        let mldsa_pub = hello
            .mldsa_pub
            .as_deref()
            .and_then(|s| decode_mldsa_pub(s).map(|_| s.to_owned()));
        let now = now_ms();
        let row = Row {
            id: device_id(key),
            key: *key,
            name: hello.name,
            platform: hello.platform,
            paired_at_ms: now,
            last_seen_ms: 0,
            revoked_ms: None,
            push: None,
            widget_push: None,
            mlkem_pub,
            v2_confirmed_ms: (v2 || v3).then_some(now),
            mldsa_pub,
            v3_confirmed_ms: v3.then_some(now),
        };
        st.devices.insert(row.clone());
        row
    };
    // 224 §16.12: a one-time link claim's PSK is spent now.
    crate::claim::consumed(&c.ctx.rt.data_dir, &psk);
    // `LinkPaired` first: a consumer that treats `LinkPairing { key: None }`
    // as "expired" (the CLI, the TUI card) must already know it succeeded.
    c.ctx
        .rt
        .publish(LinkEvent::LinkPaired {
            device: row.device(true),
        })
        .await;
    c.ctx
        .rt
        .publish(LinkEvent::LinkPairing {
            key: None,
            expires_at_ms: None,
        })
        .await;
    // 69: the replicated registry changed (the engine pairing path; the mesh
    // path adds `DevicePaired { id }`).
    c.ctx.rt.publish(LinkEvent::DevicesChanged).await;
    mark_online(c, key, Uplink::Engine).await;
    true
}

/// The mesh path's commit (69 decision 3): the pending row was consumed at
/// the handshake, so the first record decrypting under its PSK is the proof;
/// write the replicated `devices` row. `false` when the registry filled up
/// meanwhile.
async fn commit_mesh_pairing(
    c: &Conn,
    key: &[u8; 32],
    hello: PairHello,
    v2: bool,
    v3: bool,
) -> bool {
    let id = {
        let mut st = c.ctx.lock();
        if st.devices.len() >= st.cfg.max_devices {
            return false;
        }
        let mlkem_pub = hello
            .mlkem_pub
            .as_deref()
            .and_then(|s| decode_mlkem_pub(s).map(|_| s.to_owned()));
        let mldsa_pub = hello
            .mldsa_pub
            .as_deref()
            .and_then(|s| decode_mldsa_pub(s).map(|_| s.to_owned()));
        let now = now_ms();
        let row = Row {
            id: device_id(key),
            key: *key,
            name: hello.name,
            platform: hello.platform,
            paired_at_ms: now,
            last_seen_ms: 0,
            revoked_ms: None,
            push: None,
            widget_push: None,
            mlkem_pub,
            v2_confirmed_ms: (v2 || v3).then_some(now),
            mldsa_pub,
            v3_confirmed_ms: v3.then_some(now),
        };
        st.devices.insert(row.clone());
        row.id
    };
    tracing::info!(device = %id, "device paired to the mesh");
    c.ctx.rt.publish(LinkEvent::DevicePaired { id }).await;
    c.ctx.rt.publish(LinkEvent::DevicesChanged).await;
    mark_online(c, key, Uplink::Mesh).await;
    true
}

/// `methods` with `peer` in its extensions: what one conn's requests dispatch into.
fn peer_methods(methods: &jsonrpsee::Methods, peer: RpcPeer) -> jsonrpsee::Methods {
    let mut m = methods.clone();
    m.extensions_mut().insert(peer);
    m
}

/// One request: response first, then every subscription notification for as
/// long as the conn (holder of `resp_rx`) lives.
async fn dispatch(
    methods: Arc<jsonrpsee::Methods>,
    text: Vec<u8>,
    tx: mpsc::Sender<Box<JsonRawValue>>,
) {
    let Ok(text) = String::from_utf8(text) else {
        let _ = tx.send(parse_error()).await;
        return;
    };
    match methods.raw_json_request(&text, SUB_BUF).await {
        Ok((resp, mut rx)) => {
            if tx.send(resp).await.is_err() {
                return;
            }
            while let Some(n) = rx.recv().await {
                if tx.send(n).await.is_err() {
                    return;
                }
            }
        }
        Err(_) => {
            let _ = tx.send(parse_error()).await;
        }
    }
}

fn parse_error() -> Box<JsonRawValue> {
    JsonRawValue::from_string(
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}"#.to_owned(),
    )
    .expect("static JSON is valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keypair() -> ([u8; 32], [u8; 32]) {
        let kp = Builder::new(params("IK").unwrap())
            .generate_keypair()
            .unwrap();
        let private: [u8; 32] = kp.private.as_slice().try_into().unwrap();
        (private, crate::identity::public_of(&private))
    }

    fn initiator(
        pattern: &str,
        dev: &[u8; 32],
        h: &Identity,
        psk: Option<&[u8; 32]>,
    ) -> snow::HandshakeState {
        let prologue = h.prologue();
        let mut b = Builder::new(params(pattern).unwrap())
            .local_private_key(dev)
            .unwrap()
            .remote_public_key(&h.public)
            .unwrap()
            .prologue(&prologue)
            .unwrap();
        if let Some(psk) = psk {
            b = b.psk(2, psk).unwrap();
        }
        b.build_initiator().unwrap()
    }

    #[test]
    fn split_reassemble_round_trip() {
        for len in [
            0usize,
            1,
            MAX_CHUNK - 1,
            MAX_CHUNK,
            MAX_CHUNK + 1,
            3 * MAX_CHUNK + 7,
        ] {
            let text: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let recs: Vec<Vec<u8>> = split(&text).collect();
            assert_eq!(recs.len(), len.div_ceil(MAX_CHUNK).max(1));
            assert!(recs.iter().all(|r| r.len() <= 1 + MAX_CHUNK));
            let mut asm = Reassembler::default();
            let mut out = None;
            for (i, r) in recs.iter().enumerate() {
                let got = asm.push(r).unwrap();
                assert_eq!(got.is_some(), i + 1 == recs.len());
                out = got;
            }
            assert_eq!(out.unwrap(), text);
        }
    }

    /// P0: `Reassembler` rejects oversized multi-frame messages cleanly with `ReassembleError`
    /// and clears its buffer instead of growing unboundedly until OOM.
    #[test]
    fn reassembler_rejects_oversized_messages() {
        let mut guest_asm = Reassembler::with_limit(MAX_GUEST_MSG);
        // Exact boundary succeeds.
        let exact = vec![b'a'; MAX_GUEST_MSG];
        let mut out = None;
        for rec in split(&exact) {
            out = guest_asm.push(&rec).unwrap();
        }
        assert_eq!(out.unwrap().len(), MAX_GUEST_MSG);

        // One byte over the limit fails cleanly before FIN (no-FIN continuation flood).
        let chunk = vec![0u8; 1 + MAX_CHUNK]; // flags = 0 (no FIN), MAX_CHUNK bytes
        let mut overflowed = false;
        for _ in 0..=(MAX_GUEST_MSG / MAX_CHUNK + 2) {
            if let Err(err) = guest_asm.push(&chunk) {
                assert_eq!(err.limit, MAX_GUEST_MSG);
                overflowed = true;
                break;
            }
        }
        assert!(
            overflowed,
            "expected Reassembler to reject oversized stream"
        );

        // After overflow, buffer is cleared and small messages work again.
        let ok = guest_asm.push(&[1, b'o', b'k']).unwrap();
        assert_eq!(ok.as_deref(), Some(&b"ok"[..]));
    }

    #[test]
    fn reassembler_accepts_40_mib_auth_and_refuses_oversized_guest() {
        let payload_len = 40 * 1024 * 1024;
        let payload: Vec<u8> = (0..payload_len).map(|i| (i % 251) as u8).collect();
        let mut auth_asm = Reassembler::with_limit(MAX_AUTH_MSG);
        let mut out = None;
        for rec in split(&payload) {
            out = auth_asm
                .push(&rec)
                .expect("40 MiB authenticated message must fit under MAX_AUTH_MSG");
        }
        assert_eq!(out.as_deref(), Some(payload.as_slice()));

        // Guests remain capped at MAX_GUEST_MSG (1 MiB).
        let mut guest_asm = Reassembler::with_limit(MAX_GUEST_MSG);
        let oversized_guest = vec![b'g'; MAX_GUEST_MSG + 1];
        let mut guest_err = None;
        for rec in split(&oversized_guest) {
            if let Err(err) = guest_asm.push(&rec) {
                guest_err = Some(err);
                break;
            }
        }
        assert_eq!(
            guest_err,
            Some(ReassembleError {
                limit: MAX_GUEST_MSG
            }),
            "guest message over 1 MiB must still be refused"
        );
    }

    /// `null` when the call carries no peer.
    async fn peer_id(m: &jsonrpsee::Methods) -> Option<u64> {
        let (resp, _) = m
            .raw_json_request(r#"{"jsonrpc":"2.0","id":1,"method":"peer"}"#, 1)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(resp.get()).unwrap();
        v["result"].as_u64()
    }

    #[tokio::test]
    async fn peer_is_per_conn_clone() {
        let mut module = jsonrpsee::RpcModule::new(());
        module
            .register_method("peer", |_, _, ext| ext.get::<RpcPeer>().map(RpcPeer::id))
            .unwrap();
        let base: jsonrpsee::Methods = module.into();
        // No conn → no peer; nothing authenticates a bare dispatch.
        assert_eq!(peer_id(&base).await, None);

        let (a, guard_a) = RpcPeer::open();
        let (b, guard_b) = RpcPeer::open();
        assert_ne!(a.id(), b.id());
        let ma = peer_methods(&base, a.clone());
        let mb = peer_methods(&base, b.clone());
        // Every request on a conn sees that conn's peer; another conn sees its own.
        assert_eq!(peer_id(&ma).await, Some(a.id()));
        assert_eq!(peer_id(&ma).await, Some(a.id()));
        assert_eq!(peer_id(&mb).await, Some(b.id()));
        assert_eq!(peer_id(&base).await, None);

        // Closing one conn closes only its peer, even via clones taken earlier.
        let closed_a = a.closed();
        drop(guard_a);
        closed_a.await;
        assert!(a.is_closed());
        assert!(!b.is_closed());
        drop(guard_b);
        assert!(b.is_closed());
    }

    #[test]
    fn ik_then_ikpsk2_fallback() {
        let (hpriv, _) = keypair();
        let harness = Identity::from_private(hpriv);
        let (dpriv, dpub) = keypair();
        let psk = [9u8; 32];
        let mut msg1 = vec![0u8; MAX_MSG];
        let mut buf = vec![0u8; MAX_MSG];

        // Unknown device, IK, no pairing → a guest conn (59 §8.3), with the handshake hash both sides hold.
        let mut dev = initiator("IK", &dpriv, &harness, None);
        let n = dev.write_message(&[], &mut msg1).unwrap();
        let Some(Handshake::Guest {
            key,
            msg2,
            handshake_hash,
            ..
        }) = respond(&msg1[..n], &harness, "h", |_| false, |_| false, |_| None)
        else {
            panic!("expected guest");
        };
        assert_eq!(key, dpub);
        dev.read_message(&msg2, &mut buf).unwrap();
        assert_eq!(dev.get_handshake_hash(), &handshake_hash);
        // A payload longer than the mode byte is still refused.
        let mut dev = initiator("IK", &dpriv, &harness, None);
        let n = dev.write_message(&[2, 2], &mut msg1).unwrap();
        assert!(respond(&msg1[..n], &harness, "h", |_| false, |_| false, |_| None).is_none());

        // Unknown device, IKpsk2 msg1 with a pending hint → Pair; IK read fails cleanly first.
        let mut dev = initiator("IKpsk2", &dpriv, &harness, Some(&psk));
        let hello = br#"{"name":"iPhone","platform":"ios","pending":"p1","future":1}"#;
        let n = dev.write_message(hello, &mut msg1).unwrap();
        // psk2 is mixed after `se`: msg1 reads under any secret, so a wrong
        // secret only shows when the device cannot read msg2 (and its first
        // record would not decrypt here — nothing is enrolled before that).
        let Some(Handshake::Pair { msg2: bad_msg2, .. }) = respond(
            &msg1[..n],
            &harness,
            "h",
            |_| false,
            |_| false,
            |_| Some([0u8; 32]),
        ) else {
            panic!("msg1 must read under any psk");
        };
        assert!(dev.read_message(&bad_msg2, &mut buf).is_err());
        // No PSK for the hint → refused before msg2.
        assert!(
            respond(
                &msg1[..n],
                &harness,
                "h",
                |_| false,
                |_| false,
                |hint| {
                    assert_eq!(hint, Some("p1"));
                    None
                }
            )
            .is_none()
        );
        let Some(Handshake::Pair {
            mut transport,
            key,
            hello,
            psk: chosen,
            msg2,
            ..
        }) = respond(
            &msg1[..n],
            &harness,
            "Sky",
            |_| false,
            |_| false,
            |hint| (hint == Some("p1")).then_some(psk),
        )
        else {
            panic!("expected pairing");
        };
        assert_eq!(key, dpub);
        assert_eq!(chosen, psk);
        assert_eq!(
            (
                hello.name.as_str(),
                hello.platform.as_str(),
                hello.pending.as_deref()
            ),
            ("iPhone", "ios", Some("p1"))
        );
        let n = dev.read_message(&msg2, &mut buf).unwrap();
        assert_eq!(&buf[..n], br#"{"name":"Sky"}"#);
        let mut dev_t = dev.into_transport_mode().unwrap();
        // First transport record both ways.
        let n = dev_t.write_message(&[1, b'{', b'}'], &mut buf).unwrap();
        let enc = buf[..n].to_vec();
        let n = transport.read_message(&enc, &mut buf).unwrap();
        assert_eq!(&buf[..n], &[1, b'{', b'}']);

        // Known device, IK → Session with SessionHello.
        let mut dev = initiator("IK", &dpriv, &harness, None);
        let n = dev.write_message(&[], &mut msg1).unwrap();
        let Some(Handshake::Session {
            mut transport,
            key,
            msg2,
            mode,
            ..
        }) = respond(
            &msg1[..n],
            &harness,
            "Sky",
            |k| k == &dpub,
            |_| false,
            |_| Some(psk),
        )
        else {
            panic!("expected session");
        };
        assert_eq!((key, mode), (dpub, 0));
        let n = dev.read_message(&msg2, &mut buf).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&buf[..n]).unwrap();
        assert_eq!(v["name"], "Sky");
        assert_eq!(v["version"], platform::version::get());
        let mut dev_t = dev.into_transport_mode().unwrap();
        let n = transport.write_message(b"\x01hi", &mut buf).unwrap();
        let enc = buf[..n].to_vec();
        let n = dev_t.read_message(&enc, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x01hi");

        // Another (unpaired) key sends IK while a pairing is pending: IK reads → guest, not pairing.
        let (opriv, opub) = keypair();
        let mut other = initiator("IK", &opriv, &harness, None);
        let n = other.write_message(&[], &mut msg1).unwrap();
        assert!(matches!(
            respond(
                &msg1[..n],
                &harness,
                "h",
                |k| k == &dpub,
                |_| false,
                |_| Some(psk)
            ),
            Some(Handshake::Guest { key, .. }) if key == opub
        ));
    }

    #[test]
    fn guest_gate_admits_member_methods_only() {
        for m in GUEST_METHODS {
            let req = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{m}","params":[]}}"#);
            assert!(guest_gate(req.as_bytes()).is_none(), "{m}");
        }
        for m in [
            "list_sessions",
            "doc_list",
            "doc_link_create",
            "doc_members",
            "info",
            "send_input",
        ] {
            let req = format!(r#"{{"jsonrpc":"2.0","id":"a-{m}","method":"{m}","params":[]}}"#);
            let refused = guest_gate(req.as_bytes()).expect(m);
            let v: serde_json::Value = serde_json::from_str(refused.get()).unwrap();
            assert_eq!(v["id"], format!("a-{m}"));
            assert_eq!(v["error"]["code"], -32601);
        }
        // No id → null id; no method → jsonrpsee's problem, not ours; garbage passes through too.
        let v: serde_json::Value = serde_json::from_str(
            guest_gate(br#"{"jsonrpc":"2.0","method":"info"}"#)
                .unwrap()
                .get(),
        )
        .unwrap();
        assert!(v["id"].is_null());
        assert!(guest_gate(br#"{"jsonrpc":"2.0","id":1}"#).is_none());
        assert!(guest_gate(b"not json").is_none());
    }

    /// 213 §3: the Sharing hub's methods are owner-only: never in `GUEST_METHODS`, refused at the gate.
    #[test]
    fn guest_gate_refuses_sharing_hub_methods() {
        for m in ["sharing_list", "sharing_revoke"] {
            assert!(!GUEST_METHODS.contains(&m), "{m}");
            let req = format!(r#"{{"jsonrpc":"2.0","id":7,"method":"{m}","params":[]}}"#);
            let refused = guest_gate(req.as_bytes()).expect(m);
            let v: serde_json::Value = serde_json::from_str(refused.get()).unwrap();
            assert_eq!(v["error"]["code"], -32601, "{m}");
        }
    }

    /// 171 §13.2: guests read a note's replicated latest outputs, and nothing else of cells —
    /// every press, kernel and full-output method stays off the guest list.
    #[test]
    fn guest_gate_admits_cell_latest_only_of_the_cell_methods() {
        assert!(GUEST_METHODS.contains(&"cell_latest"));
        let req = br#"{"jsonrpc":"2.0","id":1,"method":"cell_latest","params":["d1"]}"#;
        assert!(guest_gate(req).is_none());
        for m in [
            "cell_run",
            "cell_run_all",
            "cell_stop",
            "cell_input",
            "cell_ask",
            "cell_attach",
            "cell_state",
            "cell_run_get",
            "cell_output",
            "cell_output_file",
            "cell_runs",
            "cell_interpreters",
            "cell_kernel_restart",
            "cell_kernel_close",
            "cell_env_refresh",
            "cell_live",
        ] {
            let req = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{m}","params":[]}}"#);
            let refused = guest_gate(req.as_bytes()).expect(m);
            let v: serde_json::Value = serde_json::from_str(refused.get()).unwrap();
            assert_eq!(v["error"]["code"], -32601, "{m}");
        }
    }

    #[test]
    fn guest_gate_admits_doc_get_attachment_and_refuses_get_attachment() {
        assert!(GUEST_METHODS.contains(&"doc_get_attachment"));
        let req = br#"{"jsonrpc":"2.0","id":1,"method":"doc_get_attachment","params":["d1","attachments/deadbeef12345678.png"]}"#;
        assert!(guest_gate(req).is_none());
        for m in [
            "get_attachment",
            "put_attachment",
            "put_session_attachment",
            "get_artifact",
            "list_artifacts",
            "export_artifact",
        ] {
            assert!(!GUEST_METHODS.contains(&m), "{m}");
            let req = format!(r#"{{"jsonrpc":"2.0","id":9,"method":"{m}","params":[]}}"#);
            let refused = guest_gate(req.as_bytes()).expect(m);
            let v: serde_json::Value = serde_json::from_str(refused.get()).unwrap();
            assert_eq!(v["error"]["code"], -32601, "{m}");
        }
    }

    #[test]
    fn guest_bucket_admits_ten_per_minute() {
        let mut b = crate::state::Bucket::default();
        let t0 = std::time::Instant::now();
        for _ in 0..10 {
            assert!(b.take(10, t0));
        }
        assert!(!b.take(10, t0));
        // Six seconds refill one token; a minute refills the lot but never past the cap.
        assert!(b.take(10, t0 + Duration::from_secs(6)));
        assert!(!b.take(10, t0 + Duration::from_secs(6)));
        let t1 = t0 + Duration::from_secs(600);
        for _ in 0..10 {
            assert!(b.take(10, t1));
        }
        assert!(!b.take(10, t1));
    }

    /// A mesh conn task over channels, registered in `mesh_conns` as the
    /// uplink does it: the map owns the only inbound sender, so removing the
    /// entry (a relay `CLOSE`) ends the task. Returns the conn's outbound frames.
    fn mesh_conn(ctx: &Arc<Ctx>, id: u32) -> mpsc::Receiver<Message> {
        let (inbound, rx) = mpsc::channel(16);
        let (out, out_rx) = mpsc::channel(64);
        let cancel = CancellationToken::new();
        ctx.lock().mesh_conns.insert(
            id,
            ConnHandle {
                device: None,
                pending_key: None,
                inbound,
                cancel: cancel.clone(),
            },
        );
        tokio::spawn(run_mesh(Conn {
            ctx: ctx.clone(),
            id,
            inbound: rx,
            out,
            cancel,
        }));
        out_rx
    }

    /// One relay `DATA` payload into conn `id`.
    async fn data(ctx: &Ctx, id: u32, payload: &[u8]) {
        let tx = ctx.lock().mesh_conns[&id].inbound.clone();
        tx.send(Bytes::copy_from_slice(payload)).await.unwrap();
    }

    /// Next frame from the conn as `(op, conn, payload)`.
    async fn frame(out: &mut mpsc::Receiver<Message>) -> (u8, u32, Bytes) {
        let Some(Message::Binary(b)) = tokio::time::timeout(Duration::from_secs(5), out.recv())
            .await
            .expect("frame")
        else {
            panic!("binary frame");
        };
        uplink::parse(&b).unwrap()
    }

    /// Encrypt one JSON-RPC message as the device would and hand its records to conn `id`.
    async fn device_send(ctx: &Ctx, id: u32, t: &mut TransportState, text: &str) {
        let mut buf = vec![0u8; MAX_MSG];
        for rec in split(text.as_bytes()) {
            let n = t.write_message(&rec, &mut buf).unwrap();
            data(ctx, id, &buf[..n]).await;
        }
    }

    /// One JSON-RPC response as the device reads it (records until FIN).
    async fn device_recv(
        t: &mut TransportState,
        rx: &mut mpsc::Receiver<Message>,
    ) -> serde_json::Value {
        let mut asm = Reassembler::default();
        let mut buf = vec![0u8; MAX_MSG];
        loop {
            let (op, _, payload) = frame(rx).await;
            assert_eq!(op, uplink::OP_DATA);
            let n = t.read_message(&payload, &mut buf).unwrap();
            if let Some(text) = asm.push(&buf[..n]).unwrap() {
                return serde_json::from_slice(&text).unwrap();
            }
        }
    }

    /// A device does IKpsk2 with `psk` and `hello`, then sends one record.
    /// `Ok(out)` once the record was answered; `Err(reason)` when refused.
    async fn pair_attempt(
        ctx: &Arc<Ctx>,
        id: u32,
        hub: &Identity,
        dev: &[u8; 32],
        psk: &[u8; 32],
        hello: &[u8],
    ) -> Result<mpsc::Receiver<Message>, u8> {
        let mut out = mesh_conn(ctx, id);
        let mut hs = initiator("IKpsk2", dev, hub, Some(psk));
        let mut msg1 = vec![0u8; MAX_MSG];
        let n = hs.write_message(hello, &mut msg1).unwrap();
        data(ctx, id, &msg1[..n]).await;
        let (op, c, payload) = frame(&mut out).await;
        assert_eq!(c, id);
        if op == uplink::OP_CLOSE {
            return Err(payload[0]);
        }
        assert_eq!(op, uplink::OP_DATA);
        let mut buf = vec![0u8; MAX_MSG];
        hs.read_message(&payload, &mut buf)
            .expect("msg2 under the right PSK");
        let mut t = hs.into_transport_mode().unwrap();
        // The first record is the proof; `{}` gets jsonrpsee's parse error back.
        let n = t.write_message(b"\x01{}", &mut buf).unwrap();
        data(ctx, id, &buf[..n]).await;
        let (op, _, _) = frame(&mut out).await;
        assert_eq!(op, uplink::OP_DATA, "a response record, not a CLOSE");
        Ok(out)
    }

    /// A dispatch with one member-only method: `info` answers a session, the guest gate refuses it.
    fn dispatch_with_info(ctx: &Ctx) {
        let mut module = jsonrpsee::RpcModule::new(());
        module.register_method("info", |_, _, _| true).unwrap();
        let acp: crate::types::AcpServe = Arc::new(|_, _| Box::pin(async {}));
        ctx.set_dispatch(crate::types::SetDispatch {
            methods: module.into(),
            acp,
        });
    }

    /// 69 decisions 3–4 on the mesh path: a device whose hello names a
    /// pending row another engine wrote pairs (the row is consumed, the
    /// `devices` row written, `last_seen_ms` set on close); once revoked its
    /// `IK` is refused with `CLOSE 3` before msg2 — not a guest, not a session.
    #[tokio::test]
    async fn mesh_conn_pairs_from_a_replicated_pending_row_and_refuses_revoked() {
        use crate::mesh_uplink::testing;
        let hub = testing::identity();
        let ctx = testing::ctx("ws://x", None, Some(hub.clone()));
        dispatch_with_info(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let vault = Arc::new(
            secrets::Vault::open(dir.path(), secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let store = crate::store::Store::open(&dir.path().join(crate::store::DB))
            .await
            .unwrap();
        ctx.lock().pending = crate::devices::Pending::new(Some(store.clone()), Some(vault.clone()));

        // Engine B shows the QR: its own mirror writes the row; ours learns it from the table.
        let mut b = crate::devices::Pending::new(Some(store.clone()), Some(vault));
        let (pending_id, psk, _) = b.create("work").unwrap();
        let rows = loop {
            let rows = store.pending().await.unwrap();
            if !rows.is_empty() {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(crate::follow::reload_pending(&ctx, rows.clone()));
        assert!(
            !crate::follow::reload_pending(&ctx, rows),
            "already mirrored"
        );

        let (dpriv, dpub) = keypair();
        let hello = format!(r#"{{"name":"iPhone","platform":"ios","pending":"{pending_id}"}}"#);
        let _out = pair_attempt(&ctx, 1, &hub, &dpriv, &psk, hello.as_bytes())
            .await
            .expect("paired");
        {
            let st = ctx.lock();
            let row = st
                .devices
                .by_key(&dpub)
                .expect("devices row written at the first record");
            assert_eq!(
                (row.name.as_str(), row.platform.as_str(), row.last_seen_ms),
                ("iPhone", "ios", 0)
            );
            assert_eq!(st.mesh_conns[&1].device, Some(dpub), "online");
            assert!(st.pending.is_empty(), "the pending row was consumed");
        }
        // Session close (a relay CLOSE): the task ends and `last_seen_ms` is written.
        ctx.lock().mesh_conns.remove(&1);
        testing::until(|| ctx.lock().devices.by_key(&dpub).unwrap().last_seen_ms > 0).await;

        // Known device: IK → session; `info` answers.
        let mut out = mesh_conn(&ctx, 2);
        let mut hs = initiator("IK", &dpriv, &hub, None);
        let mut msg1 = vec![0u8; MAX_MSG];
        let n = hs.write_message(&[], &mut msg1).unwrap();
        data(&ctx, 2, &msg1[..n]).await;
        let (op, _, msg2) = frame(&mut out).await;
        assert_eq!(op, uplink::OP_DATA);
        let mut buf = vec![0u8; MAX_MSG];
        hs.read_message(&msg2, &mut buf).unwrap();
        let mut t = hs.into_transport_mode().unwrap();
        testing::until(|| {
            ctx.lock()
                .mesh_conns
                .get(&2)
                .is_some_and(|h| h.device == Some(dpub))
        })
        .await;
        device_send(
            &ctx,
            2,
            &mut t,
            r#"{"jsonrpc":"2.0","id":1,"method":"info"}"#,
        )
        .await;
        assert_eq!(device_recv(&mut t, &mut out).await["result"], true);
        ctx.lock().mesh_conns.remove(&2);
        assert!(out.recv().await.is_none(), "conn task ended");

        // Revoked (here or, replicated, anywhere): the same IK is refused before msg2 — the app
        // shows "revoked — pair again" on 3 (69 smoke invariant 6); unknown statics are guests.
        let id = device_id(&dpub);
        assert!(ctx.lock().devices.remove(&id).is_some());
        let mut out = mesh_conn(&ctx, 3);
        let mut hs = initiator("IK", &dpriv, &hub, None);
        let n = hs.write_message(&[2], &mut msg1).unwrap();
        data(&ctx, 3, &msg1[..n]).await;
        assert_eq!(
            frame(&mut out).await,
            (uplink::OP_CLOSE, 3, Bytes::from_static(&[CLOSE_REFUSED]))
        );
        assert!(out.recv().await.is_none(), "conn task ended");
        assert!(
            ctx.lock().mesh_conns.is_empty(),
            "a refused conn leaves no handle behind"
        );
    }

    /// A hint-less hello (older app, 3-part string) pairs only while exactly
    /// one pending row is live; with two it is refused, and a wrong hint
    /// falls back the same way.
    #[tokio::test]
    async fn mesh_conn_without_a_hint_needs_exactly_one_live_pending_row() {
        use crate::mesh_uplink::testing;
        let hub = testing::identity();
        let ctx = testing::ctx("ws://x", None, Some(hub.clone()));
        dispatch_with_info(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let vault = Arc::new(
            secrets::Vault::open(dir.path(), secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        ctx.lock().pending = crate::devices::Pending::new(None, Some(vault));
        let hello = br#"{"name":"Mac","platform":"macos"}"#;

        // Two live rows: nothing to fall back to.
        let (_, psk1, _) = ctx.lock().pending.create("a").unwrap();
        let (id_b, _, _) = ctx.lock().pending.create("b").unwrap();
        let (d1, _) = keypair();
        assert_eq!(
            pair_attempt(&ctx, 1, &hub, &d1, &psk1, hello).await.err(),
            Some(CLOSE_REFUSED)
        );
        assert_eq!(ctx.lock().pending.len(), 2, "nothing consumed by a refusal");

        // Exactly one live row: a hint-less device gets it — so does one with a stale hint.
        assert!(ctx.lock().pending.take(&id_b).is_some());
        let (d2, d2pub) = keypair();
        let stale = br#"{"name":"Mac","platform":"macos","pending":"gone"}"#;
        let _out = pair_attempt(&ctx, 2, &hub, &d2, &psk1, stale)
            .await
            .expect("single live row");
        assert!(ctx.lock().devices.by_key(&d2pub).is_some());
        assert!(ctx.lock().pending.is_empty());

        // The registry is full: the PSK is not even chosen.
        let (_, psk3, _) = ctx.lock().pending.create("c").unwrap();
        ctx.lock().cfg.max_devices = 1;
        let (d3, _) = keypair();
        assert_eq!(
            pair_attempt(&ctx, 3, &hub, &d3, &psk3, hello).await.err(),
            Some(CLOSE_REFUSED)
        );
        assert_eq!(
            ctx.lock().pending.len(),
            1,
            "kept for when a device is revoked"
        );
    }

    /// 69 §5 (Y): a mesh-uplink conn answers `IK` with the MESH static; an unknown static is a guest
    /// on that identity exactly as on the engine uplink — gated to [`GUEST_METHODS`], registered in
    /// `State::mesh_conns` under its static (what `DropGuest` finds through `State::all_conns`),
    /// closed by that handle's token.
    #[tokio::test]
    async fn mesh_uplink_conn_admits_a_guest_against_the_mesh_static_and_drop_guest_closes_it() {
        use crate::mesh_uplink::testing;
        let mesh = testing::identity();
        let engine = testing::identity();
        let (gpriv, gpub) = keypair();
        let ctx = testing::ctx("ws://x", Some(engine.clone()), Some(mesh.clone()));
        // The dispatch: `doc_join` answers the guest's static from the peer the conn put in the extensions.
        let mut module = jsonrpsee::RpcModule::new(());
        module
            .register_method("doc_join", |_, _, ext| {
                let g = ext
                    .get::<RpcPeer>()
                    .and_then(|p| p.guest())
                    .expect("guest peer");
                g.mark_joined();
                crate::devices::device_id(&g.key)
            })
            .unwrap();
        ctx.set_dispatch(crate::types::SetDispatch {
            methods: module.into(),
            acp: Arc::new(|_, _| Box::pin(async {})),
        });
        let mut out = mesh_conn(&ctx, 1);

        // The guest dials the MESH identity (prologue and static from the share URL's mesh id).
        let mut dev = initiator("IK", &gpriv, &mesh, None);
        let mut msg1 = vec![0u8; MAX_MSG];
        let n = dev.write_message(&[2], &mut msg1).unwrap();
        data(&ctx, 1, &msg1[..n]).await;
        let (op, _, msg2) = frame(&mut out).await;
        assert_eq!(op, uplink::OP_DATA);
        let mut buf = vec![0u8; MAX_MSG];
        dev.read_message(&msg2, &mut buf).unwrap();
        let mut dev = dev.into_transport_mode().unwrap();
        assert_eq!(
            ctx.lock().mesh_conns[&1].device,
            Some(gpub),
            "registered under the guest static"
        );

        // Off the guest list: refused by the gate, never dispatched.
        device_send(
            &ctx,
            1,
            &mut dev,
            r#"{"jsonrpc":"2.0","id":1,"method":"doc_link_create","params":[]}"#,
        )
        .await;
        let v = device_recv(&mut dev, &mut out).await;
        assert_eq!(v["error"]["code"], -32601);
        // `doc_join` reaches the dispatch as this guest.
        device_send(
            &ctx,
            1,
            &mut dev,
            r#"{"jsonrpc":"2.0","id":2,"method":"doc_join","params":[]}"#,
        )
        .await;
        let v = device_recv(&mut dev, &mut out).await;
        assert_eq!(v["result"], crate::devices::device_id(&gpub));

        // `DropGuest` (59 §8.4, C2): the actor cancels every conn of both uplinks with this static —
        // so this one goes with `CLOSE 0`.
        let dropped: Vec<_> = ctx
            .lock()
            .all_conns()
            .filter(|c| c.device == Some(gpub))
            .map(|c| c.cancel.clone())
            .collect();
        assert_eq!(dropped.len(), 1);
        dropped[0].cancel();
        assert_eq!(
            frame(&mut out).await,
            (uplink::OP_CLOSE, 1, Bytes::from_static(&[CLOSE_NORMAL]))
        );
        assert!(out.recv().await.is_none(), "conn task ended");
        assert!(
            ctx.lock().mesh_conns.is_empty(),
            "the conn task removed itself"
        );

        // The engine identity does not answer for the mesh: a guest dialling the ENGINE static on the
        // mesh uplink fails the handshake and is refused.
        let mut out = mesh_conn(&ctx, 1);
        let mut dev = initiator("IK", &gpriv, &engine, None);
        let n = dev.write_message(&[2], &mut msg1).unwrap();
        data(&ctx, 1, &msg1[..n]).await;
        assert_eq!(
            frame(&mut out).await,
            (uplink::OP_CLOSE, 1, Bytes::from_static(&[CLOSE_REFUSED]))
        );
        assert!(out.recv().await.is_none(), "conn task ended");
    }

    /// 183 §12.10, lifted 2026-11-17: over the transport itself, a paired phone (a known static,
    /// `IK` → session) reaches every share RPC as its owner peer (remote, not a guest, not
    /// internal); an unknown static (a share-link guest) is refused each with `-32601` by the
    /// gate, and the dispatch never sees it.
    #[tokio::test]
    async fn a_paired_device_reaches_the_share_rpcs_and_a_guest_is_refused_them() {
        use crate::mesh_uplink::testing;
        const SHARE: [&str; 6] = [
            "contact_list",
            "contact_update",
            "contact_remove",
            "a2a_exports",
            "a2a_export_put",
            "a2a_export_remove",
        ];
        let mesh = testing::identity();
        let ctx = testing::ctx("ws://x", None, Some(mesh.clone()));
        let (dpriv, dpub) = keypair();
        let mut module = jsonrpsee::RpcModule::new(());
        for m in SHARE {
            module
                .register_method(m, move |_, _, ext| {
                    let p = ext.get::<RpcPeer>().expect("conn peer");
                    assert!(p.guest().is_none(), "a guest reached the dispatch");
                    p.remote() && !p.is_internal() && p.device() == Some(dpub)
                })
                .unwrap();
        }
        ctx.set_dispatch(crate::types::SetDispatch {
            methods: module.into(),
            acp: Arc::new(|_, _| Box::pin(async {})),
        });
        ctx.lock().devices.insert(crate::devices::Row {
            id: device_id(&dpub),
            key: dpub,
            name: "iPhone".into(),
            platform: "ios".into(),
            paired_at_ms: 1,
            last_seen_ms: 0,
            revoked_ms: None,
            push: None,
            widget_push: None,
            mlkem_pub: None,
            v2_confirmed_ms: None,
            mldsa_pub: None,
            v3_confirmed_ms: None,
        });
        let mut msg1 = vec![0u8; MAX_MSG];
        let mut buf = vec![0u8; MAX_MSG];

        // The paired phone: a session; each call is dispatched with its owner peer.
        let mut out = mesh_conn(&ctx, 1);
        let mut hs = initiator("IK", &dpriv, &mesh, None);
        let n = hs.write_message(&[], &mut msg1).unwrap();
        data(&ctx, 1, &msg1[..n]).await;
        let (op, _, msg2) = frame(&mut out).await;
        assert_eq!(op, uplink::OP_DATA);
        hs.read_message(&msg2, &mut buf).unwrap();
        let mut t = hs.into_transport_mode().unwrap();
        for (i, m) in SHARE.iter().enumerate() {
            let req = format!(r#"{{"jsonrpc":"2.0","id":{i},"method":"{m}","params":[]}}"#);
            device_send(&ctx, 1, &mut t, &req).await;
            assert_eq!(device_recv(&mut t, &mut out).await["result"], true, "{m}");
        }
        ctx.lock().mesh_conns.remove(&1);

        // An unknown static: a guest, refused every share RPC before dispatch.
        let (gpriv, _) = keypair();
        let mut out = mesh_conn(&ctx, 2);
        let mut g = initiator("IK", &gpriv, &mesh, None);
        let n = g.write_message(&[2], &mut msg1).unwrap();
        data(&ctx, 2, &msg1[..n]).await;
        let (op, _, msg2) = frame(&mut out).await;
        assert_eq!(op, uplink::OP_DATA);
        g.read_message(&msg2, &mut buf).unwrap();
        let mut g = g.into_transport_mode().unwrap();
        for (i, m) in SHARE.iter().enumerate() {
            let req = format!(r#"{{"jsonrpc":"2.0","id":{i},"method":"{m}","params":[]}}"#);
            device_send(&ctx, 2, &mut g, &req).await;
            assert_eq!(
                device_recv(&mut g, &mut out).await["error"]["code"],
                -32601,
                "{m}"
            );
        }
    }

    #[tokio::test]
    async fn mode_3_desktop_is_rejected_for_guests() {
        use crate::mesh_uplink::testing;
        let mesh = testing::identity();
        let (gpriv, _) = keypair();
        let ctx = testing::ctx("ws://x", None, Some(mesh.clone()));
        dispatch_with_info(&ctx);

        // `respond` itself refuses mode 3 for unknown statics.
        let mut hs = initiator("IK", &gpriv, &mesh, None);
        let mut msg1 = vec![0u8; MAX_MSG];
        let n = hs.write_message(&[3], &mut msg1).unwrap();
        assert!(respond(&msg1[..n], &mesh, "h", |_| false, |_| false, |_| None).is_none());

        // Over a live conn, a guest requesting mode 3 gets CLOSE_REFUSED before msg2.
        let mut out = mesh_conn(&ctx, 1);
        data(&ctx, 1, &msg1[..n]).await;
        assert_eq!(
            frame(&mut out).await,
            (uplink::OP_CLOSE, 1, Bytes::from_static(&[CLOSE_REFUSED]))
        );
        assert!(out.recv().await.is_none());
    }

    /// Receive one reassembled raw Noise message from the conn's outbound frames.
    async fn device_recv_raw(t: &mut TransportState, rx: &mut mpsc::Receiver<Message>) -> Vec<u8> {
        let mut asm = Reassembler::default();
        let mut buf = vec![0u8; MAX_MSG];
        loop {
            let (op, _, payload) = frame(rx).await;
            assert_eq!(op, uplink::OP_DATA);
            let n = t.read_message(&payload, &mut buf).unwrap();
            if let Some(msg) = asm.push(&buf[..n]).unwrap() {
                return msg;
            }
        }
    }

    async fn device_send_raw(tx: &mpsc::Sender<Bytes>, t: &mut TransportState, msg: &[u8]) {
        let mut buf = vec![0u8; MAX_MSG];
        for rec in split(msg) {
            let n = t.write_message(&rec, &mut buf).unwrap();
            tx.send(Bytes::copy_from_slice(&buf[..n])).await.unwrap();
        }
    }

    fn noise_pair() -> (TransportState, TransportState) {
        let (hpriv, _) = keypair();
        let harness = Identity::from_private(hpriv);
        let (dpriv, dpub) = keypair();
        let mut dev = initiator("IK", &dpriv, &harness, None);
        let mut msg1 = vec![0u8; MAX_MSG];
        let n = dev.write_message(&[3], &mut msg1).unwrap();
        let Some(Handshake::Session {
            transport: server_t,
            msg2,
            mode: 3,
            ..
        }) = respond(
            &msg1[..n],
            &harness,
            "h",
            |k| k == &dpub,
            |_| false,
            |_| None,
        )
        else {
            panic!("expected mode 3 session");
        };
        let mut buf = vec![0u8; MAX_MSG];
        dev.read_message(&msg2, &mut buf).unwrap();
        (dev.into_transport_mode().unwrap(), server_t)
    }

    #[tokio::test]
    #[allow(clippy::result_large_err)]
    async fn run_desktop_pumps_binary_ping_and_base64_fallback() {
        use crate::mesh_uplink::testing;
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

        let ctx = testing::ctx("ws://x", None, None);
        let (mut client_t, mut server_t) = noise_pair();
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let cancel = CancellationToken::new();
        let mut conn = Conn {
            ctx,
            id: 7,
            inbound: in_rx,
            out: out_tx,
            cancel,
        };

        let (near, far) = tokio::io::duplex(16 * 1024);
        // Mock websockify server checking Sec-WebSocket-Protocol: binary.
        let ws_server = tokio::spawn(async move {
            let mut ws =
                tokio_tungstenite::accept_hdr_async(far, |req: &Request, mut resp: Response| {
                    assert_eq!(
                        req.headers()
                            .get(SEC_WEBSOCKET_PROTOCOL)
                            .and_then(|v| v.to_str().ok()),
                        Some("binary")
                    );
                    resp.headers_mut()
                        .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("binary"));
                    Ok(resp)
                })
                .await
                .unwrap();
            ws.send(Message::Binary(Bytes::from_static(b"RFB 003.008\n")))
                .await
                .unwrap();
            assert_eq!(
                ws.next().await.unwrap().unwrap(),
                Message::Binary(Bytes::from_static(b"RFB 003.008\n"))
            );
            ws.send(Message::Ping(Bytes::from_static(b"hi")))
                .await
                .unwrap();
            assert_eq!(
                ws.next().await.unwrap().unwrap(),
                Message::Pong(Bytes::from_static(b"hi"))
            );
            // Text base64 fallback frame.
            ws.send(Message::Text(
                base64::engine::general_purpose::STANDARD
                    .encode(b"\x01\x02\x03")
                    .into(),
            ))
            .await
            .unwrap();
            ws.close(None).await.unwrap();
        });

        let task = tokio::spawn(async move {
            run_desktop_with(
                &mut conn,
                &mut server_t,
                None,
                Instant::now() + HANDSHAKE_DEADLINE,
                |engine| async move {
                    assert_eq!(engine.as_deref(), Some("sky-do"));
                    Ok(Box::new(near) as Box<dyn replica::ByteStream>)
                },
            )
            .await;
        });

        device_send_raw(&in_tx, &mut client_t, br#"{"engine":"sky-do"}"#).await;
        let ack: serde_json::Value =
            serde_json::from_slice(&device_recv_raw(&mut client_t, &mut out_rx).await).unwrap();
        assert_eq!(ack, serde_json::json!({ "ok": true }));

        assert_eq!(
            device_recv_raw(&mut client_t, &mut out_rx).await,
            b"RFB 003.008\n"
        );
        device_send_raw(&in_tx, &mut client_t, b"RFB 003.008\n").await;
        assert_eq!(
            device_recv_raw(&mut client_t, &mut out_rx).await,
            b"\x01\x02\x03"
        );
        assert_eq!(
            frame(&mut out_rx).await,
            (uplink::OP_CLOSE, 7, Bytes::from_static(&[CLOSE_NORMAL]))
        );
        task.await.unwrap();
        ws_server.await.unwrap();
    }

    #[tokio::test]
    async fn run_desktop_reports_open_error_and_closes_normally() {
        use crate::mesh_uplink::testing;
        let ctx = testing::ctx("ws://x", None, None);
        let (mut client_t, mut server_t) = noise_pair();
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let mut conn = Conn {
            ctx,
            id: 9,
            inbound: in_rx,
            out: out_tx,
            cancel: CancellationToken::new(),
        };

        let task = tokio::spawn(async move {
            run_desktop_with(
                &mut conn,
                &mut server_t,
                None,
                Instant::now() + HANDSHAKE_DEADLINE,
                |_| async { anyhow::bail!("this engine has no watchable desktop") },
            )
            .await;
        });

        device_send_raw(&in_tx, &mut client_t, br#"{"engine":null}"#).await;
        let ack: serde_json::Value =
            serde_json::from_slice(&device_recv_raw(&mut client_t, &mut out_rx).await).unwrap();
        assert_eq!(
            ack,
            serde_json::json!({ "error": "this engine has no watchable desktop" })
        );
        assert_eq!(
            frame(&mut out_rx).await,
            (uplink::OP_CLOSE, 9, Bytes::from_static(&[CLOSE_NORMAL]))
        );
        task.await.unwrap();
    }

    fn sample_window_reply() -> winstream::WindowOpenReply {
        winstream::WindowOpenReply {
            stream_id: "ws-1".to_owned(),
            ws_url: None,
            codec: winstream::CodecKind::Avc1,
            width_px: 1280,
            height_px: 720,
            logical_w: 640.0,
            logical_h: 360.0,
            scale: 2.0,
            title: "TextEdit".to_owned(),
            app: "TextEdit".to_owned(),
            interactive: true,
            control_mode: winstream::ControlMode::Pid,
            degraded_inplace: false,
            capabilities: winstream::WindowCapabilities {
                background_input: true,
                resize: true,
                virtual_display: true,
                take_control: true,
                encoder: winstream::EncoderBackend::Videotoolbox,
                platform: winstream::HostPlatform::Macos,
            },
            driver_host: winstream::DriverHostKind::Desktop,
        }
    }

    fn sample_window_open_req() -> winstream::WindowOpenReq {
        winstream::WindowOpenReq {
            window_id: "w-42".to_owned(),
            engine: None,
            codecs: vec![winstream::CodecKind::Avc1, winstream::CodecKind::Jpeg],
            prefer_hevc: false,
            max_edge: Some(1440),
            fps: Some(30),
            scale: Some(1),
        }
    }

    fn media_frame(
        frame_type: winstream::FrameType,
        gop_id: u32,
        seq: u32,
        payload: Vec<u8>,
    ) -> winstream::Frame {
        let mut hdr = winstream::FrameHeader::control(frame_type, payload.len() as u32);
        hdr.gop_id = gop_id;
        hdr.seq = seq;
        hdr.width_px = 1280;
        hdr.height_px = 720;
        hdr.logical_w = 640;
        hdr.logical_h = 360;
        winstream::Frame::new(hdr, payload).unwrap()
    }

    fn noise_pair_mode(mode: u8) -> (TransportState, TransportState, [u8; 32]) {
        let (hpriv, _) = keypair();
        let harness = Identity::from_private(hpriv);
        let (dpriv, dpub) = keypair();
        let mut dev = initiator("IK", &dpriv, &harness, None);
        let mut msg1 = vec![0u8; MAX_MSG];
        let n = dev.write_message(&[mode], &mut msg1).unwrap();
        let Some(Handshake::Session {
            transport: server_t,
            msg2,
            mode: got_mode,
            ..
        }) = respond(
            &msg1[..n],
            &harness,
            "h",
            |k| k == &dpub,
            |_| false,
            |_| None,
        )
        else {
            panic!("expected mode {mode} session");
        };
        assert_eq!(got_mode, mode);
        let mut buf = vec![0u8; MAX_MSG];
        dev.read_message(&msg2, &mut buf).unwrap();
        (dev.into_transport_mode().unwrap(), server_t, dpub)
    }

    type OpenWindowFn = Box<
        dyn FnOnce(
                winstream::WindowOpenReq,
            ) -> Result<winstream::BridgedWindowStream, winstream::HostError>
            + Send,
    >;

    struct MockWindowBridge {
        on_open: std::sync::Mutex<Option<OpenWindowFn>>,
    }

    #[async_trait::async_trait]
    impl winstream::WindowBridge for MockWindowBridge {
        async fn open_remote_window(
            &self,
            req: winstream::WindowOpenReq,
        ) -> Result<winstream::BridgedWindowStream, winstream::HostError> {
            let f = self
                .on_open
                .lock()
                .unwrap()
                .take()
                .expect("open_remote_window called once");
            f(req)
        }
    }

    #[tokio::test]
    async fn mode_4_window_is_rejected_for_guests() {
        use crate::mesh_uplink::testing;
        let mesh = testing::identity();
        let (gpriv, _) = keypair();
        let ctx = testing::ctx("ws://x", None, Some(mesh.clone()));
        dispatch_with_info(&ctx);

        // `respond` itself refuses mode 4 for unknown statics (guests).
        let mut hs = initiator("IK", &gpriv, &mesh, None);
        let mut msg1 = vec![0u8; MAX_MSG];
        let n = hs.write_message(&[4], &mut msg1).unwrap();
        assert!(respond(&msg1[..n], &mesh, "h", |_| false, |_| false, |_| None).is_none());

        // Over a live conn, a guest requesting mode 4 gets CLOSE_REFUSED before msg2.
        let mut out = mesh_conn(&ctx, 1);
        data(&ctx, 1, &msg1[..n]).await;
        assert_eq!(
            frame(&mut out).await,
            (uplink::OP_CLOSE, 1, Bytes::from_static(&[CLOSE_REFUSED]))
        );
        assert!(out.recv().await.is_none());
    }

    #[tokio::test]
    async fn mode_4_window_handshake_pumps_frames_and_control() {
        use crate::mesh_uplink::testing;
        let ctx = testing::ctx("ws://x", None, None);
        let (out_frame_tx, out_frame_rx) = mpsc::channel(16);
        let (in_frame_tx, mut in_frame_rx) = mpsc::channel(16);
        let reply = sample_window_reply();
        let expected_reply = reply.clone();

        ctx.rt
            .extension(winstream::WindowBridgeSlot::default)
            .set(Arc::new(MockWindowBridge {
                on_open: std::sync::Mutex::new(Some(Box::new(move |req| {
                    assert_eq!(req.window_id, "w-42");
                    Ok(winstream::BridgedWindowStream {
                        reply,
                        outbound: out_frame_rx,
                        inbound: in_frame_tx,
                    })
                }))),
            }));

        let (mut client_t, mut server_t, dev_key) = noise_pair_mode(4);
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(32);
        let mut conn = Conn {
            ctx,
            id: 14,
            inbound: in_rx,
            out: out_tx,
            cancel: CancellationToken::new(),
        };

        let task = tokio::spawn(async move {
            run_window(
                &mut conn,
                &mut server_t,
                &dev_key,
                None,
                Instant::now() + HANDSHAKE_DEADLINE,
            )
            .await;
        });

        // 1. Send WindowOpenReq and receive WindowOpenAck::Ok.
        let req_bytes = serde_json::to_vec(&sample_window_open_req()).unwrap();
        device_send_raw(&in_tx, &mut client_t, &req_bytes).await;
        let ack: winstream::WindowOpenAck =
            serde_json::from_slice(&device_recv_raw(&mut client_t, &mut out_rx).await).unwrap();
        assert_eq!(ack, winstream::WindowOpenAck::ok(expected_reply));

        // 2. Server -> client binary frames including a multi-record keyframe (> MAX_CHUNK).
        let cfg_frame = winstream::Frame::video_config(
            winstream::FrameHeader::control(winstream::FrameType::VideoConfig, 0),
            &winstream::VideoConfigPayload {
                codec: "avc1.640028".to_owned(),
                extradata: vec![1, 2, 3, 4],
            },
        )
        .unwrap();
        let big_key = media_frame(
            winstream::FrameType::VideoKey,
            1,
            1,
            vec![0xAB; MAX_CHUNK + 500],
        );
        out_frame_tx.send(cfg_frame.clone()).await.unwrap();
        out_frame_tx.send(big_key.clone()).await.unwrap();

        let got_cfg =
            winstream::Frame::decode(&device_recv_raw(&mut client_t, &mut out_rx).await).unwrap();
        assert_eq!(got_cfg, cfg_frame);
        let got_key =
            winstream::Frame::decode(&device_recv_raw(&mut client_t, &mut out_rx).await).unwrap();
        assert_eq!(got_key, big_key);

        // 3. Client -> server ClientControl binary frame.
        let ctrl = winstream::Frame::client_control(&winstream::ClientControlMsg::Resize {
            width: 1024.0,
            height: 768.0,
        })
        .unwrap();
        device_send_raw(&in_tx, &mut client_t, &ctrl.encode()).await;
        let received_ctrl = tokio::time::timeout(Duration::from_secs(5), in_frame_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received_ctrl, ctrl);

        // 4. Server sends Closed and drops outbound -> client sees Closed then CLOSE_NORMAL.
        let closed = winstream::Frame::closed(winstream::REASON_WINDOW_CLOSED).unwrap();
        out_frame_tx.send(closed.clone()).await.unwrap();
        drop(out_frame_tx);

        let got_closed =
            winstream::Frame::decode(&device_recv_raw(&mut client_t, &mut out_rx).await).unwrap();
        assert_eq!(got_closed, closed);
        assert_eq!(
            frame(&mut out_rx).await,
            (uplink::OP_CLOSE, 14, Bytes::from_static(&[CLOSE_NORMAL]))
        );
        task.await.unwrap();
    }

    #[tokio::test]
    async fn mode_4_window_reports_missing_bridge_and_open_error() {
        use crate::mesh_uplink::testing;
        // Case A: no WindowBridge registered on Runtime::extension.
        let ctx = testing::ctx("ws://x", None, None);
        let (mut client_t, mut server_t, dev_key) = noise_pair_mode(4);
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let mut conn = Conn {
            ctx,
            id: 15,
            inbound: in_rx,
            out: out_tx,
            cancel: CancellationToken::new(),
        };
        let task = tokio::spawn(async move {
            run_window(
                &mut conn,
                &mut server_t,
                &dev_key,
                None,
                Instant::now() + HANDSHAKE_DEADLINE,
            )
            .await;
        });
        let req_bytes = serde_json::to_vec(&sample_window_open_req()).unwrap();
        device_send_raw(&in_tx, &mut client_t, &req_bytes).await;
        let ack: winstream::WindowOpenAck =
            serde_json::from_slice(&device_recv_raw(&mut client_t, &mut out_rx).await).unwrap();
        assert!(matches!(ack, winstream::WindowOpenAck::Err { .. }));
        assert_eq!(
            frame(&mut out_rx).await,
            (uplink::OP_CLOSE, 15, Bytes::from_static(&[CLOSE_NORMAL]))
        );
        task.await.unwrap();

        // Case B: bridge returns policy error (`remote windows are disabled`).
        let ctx = testing::ctx("ws://x", None, None);
        ctx.rt
            .extension(winstream::WindowBridgeSlot::default)
            .set(Arc::new(MockWindowBridge {
                on_open: std::sync::Mutex::new(Some(Box::new(|_| {
                    Err(winstream::HostError::PermissionDenied(
                        "remote windows are disabled".to_owned(),
                    ))
                }))),
            }));
        let (mut client_t, mut server_t, dev_key) = noise_pair_mode(4);
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let mut conn = Conn {
            ctx,
            id: 16,
            inbound: in_rx,
            out: out_tx,
            cancel: CancellationToken::new(),
        };
        let task = tokio::spawn(async move {
            run_window(
                &mut conn,
                &mut server_t,
                &dev_key,
                None,
                Instant::now() + HANDSHAKE_DEADLINE,
            )
            .await;
        });
        device_send_raw(&in_tx, &mut client_t, &req_bytes).await;
        let ack: winstream::WindowOpenAck =
            serde_json::from_slice(&device_recv_raw(&mut client_t, &mut out_rx).await).unwrap();
        assert!(
            matches!(ack, winstream::WindowOpenAck::Err { ref error } if error.contains("remote windows are disabled")),
            "got {ack:?}"
        );
        assert_eq!(
            frame(&mut out_rx).await,
            (uplink::OP_CLOSE, 16, Bytes::from_static(&[CLOSE_NORMAL]))
        );
        task.await.unwrap();
    }

    #[tokio::test]
    async fn mode_4_window_bounded_queue_drops_deltas_under_backpressure_and_preserves_metadata() {
        use crate::mesh_uplink::testing;
        let ctx = testing::ctx("ws://x", None, None);
        let (out_frame_tx, out_frame_rx) = mpsc::channel(32);
        let (in_frame_tx, mut in_frame_rx) = mpsc::channel(16);
        let reply = sample_window_reply();

        ctx.rt
            .extension(winstream::WindowBridgeSlot::default)
            .set(Arc::new(MockWindowBridge {
                on_open: std::sync::Mutex::new(Some(Box::new(move |_| {
                    Ok(winstream::BridgedWindowStream {
                        reply,
                        outbound: out_frame_rx,
                        inbound: in_frame_tx,
                    })
                }))),
            }));

        let (mut client_t, mut server_t, dev_key) = noise_pair_mode(4);
        let (in_tx, in_rx) = mpsc::channel(16);
        // Tiny outbound channel capacity = 1 so the relay sink backpressures immediately.
        let (out_tx, mut out_rx) = mpsc::channel(1);
        let mut conn = Conn {
            ctx,
            id: 17,
            inbound: in_rx,
            out: out_tx,
            cancel: CancellationToken::new(),
        };

        let task = tokio::spawn(async move {
            run_window(
                &mut conn,
                &mut server_t,
                &dev_key,
                None,
                Instant::now() + HANDSHAKE_DEADLINE,
            )
            .await;
        });

        let req_bytes = serde_json::to_vec(&sample_window_open_req()).unwrap();
        device_send_raw(&in_tx, &mut client_t, &req_bytes).await;
        let _ack = device_recv_raw(&mut client_t, &mut out_rx).await;

        // While client stops reading `out_rx` (stalled WAN), burst VideoConfig + Key(1) +
        // 6 deltas (exceeding MAX_QUEUED_FRAMES = 3) + Geometry + Key(2) + Closed.
        let cfg = winstream::Frame::video_config(
            winstream::FrameHeader::control(winstream::FrameType::VideoConfig, 0),
            &winstream::VideoConfigPayload {
                codec: "avc1.640028".to_owned(),
                extradata: vec![9, 8, 7],
            },
        )
        .unwrap();
        let geom = winstream::Frame::geometry(&winstream::GeometryPayload {
            logical_w: 800.0,
            logical_h: 600.0,
            window_x: 0.0,
            window_y: 0.0,
            scale: 2.0,
            clamped: false,
            title: "Resized".to_owned(),
            focused: true,
            control_mode: winstream::ControlMode::Pid,
            degraded_inplace: false,
            capabilities: sample_window_reply().capabilities,
        })
        .unwrap();
        let key1 = media_frame(winstream::FrameType::VideoKey, 1, 1, vec![1; 32]);
        let key2 = media_frame(winstream::FrameType::VideoKey, 2, 10, vec![2; 32]);
        let closed = winstream::Frame::closed(winstream::REASON_WINDOW_CLOSED).unwrap();

        out_frame_tx.send(cfg.clone()).await.unwrap();
        out_frame_tx.send(key1).await.unwrap();
        for seq in 2..=7 {
            out_frame_tx
                .send(media_frame(
                    winstream::FrameType::VideoDelta,
                    1,
                    seq,
                    vec![0xD; 32],
                ))
                .await
                .unwrap();
        }
        out_frame_tx.send(geom.clone()).await.unwrap();
        // Wait until `run_window` drained the burst and triggered RequestIdr on backpressure.
        let idr_frame = tokio::time::timeout(Duration::from_secs(5), in_frame_rx.recv())
            .await
            .expect("expected RequestIdr under backpressure")
            .expect("idr frame");
        assert_eq!(
            idr_frame.header.frame_type,
            winstream::FrameType::ClientControl
        );
        let idr_msg: winstream::ClientControlMsg =
            serde_json::from_slice(&idr_frame.payload).unwrap();
        assert_eq!(idr_msg, winstream::ClientControlMsg::RequestIdr);

        // Now send the recovery keyframe (GOP 2) + Closed and resume reading on the client.
        out_frame_tx.send(key2.clone()).await.unwrap();
        out_frame_tx.send(closed.clone()).await.unwrap();
        drop(out_frame_tx);

        let mut received = Vec::new();
        loop {
            let (op, _, payload) = frame(&mut out_rx).await;
            if op == uplink::OP_CLOSE {
                assert_eq!(payload.as_ref(), &[CLOSE_NORMAL]);
                break;
            }
            assert_eq!(op, uplink::OP_DATA);
            let mut buf = vec![0u8; MAX_MSG];
            let n = client_t.read_message(&payload, &mut buf).unwrap();
            let mut asm = Reassembler::default();
            if let Some(msg) = asm.push(&buf[..n]).unwrap() {
                received.push(winstream::Frame::decode(&msg).unwrap());
            }
        }
        task.await.unwrap();

        // All non-droppable metadata + recovery keyframe must arrive; deltas were shed.
        let delta_count = received
            .iter()
            .filter(|f| f.header.frame_type == winstream::FrameType::VideoDelta)
            .count();
        assert!(
            delta_count < 6,
            "expected VideoDelta frames to be dropped under backpressure, got {delta_count}"
        );
        assert!(received.contains(&cfg), "VideoConfig must be preserved");
        assert!(received.contains(&geom), "Geometry must be preserved");
        assert!(
            received.contains(&key2),
            "recovery VideoKey must be delivered"
        );
        assert!(received.contains(&closed), "Closed must be preserved");
    }

    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn alpn_window_handler_serves_bidi_control_and_uni_per_gop_with_reset() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let rt_b = runtime::Runtime::new(Default::default(), dir_b.path().to_path_buf());

        let (out_frame_tx, out_frame_rx) = mpsc::channel(16);
        let (in_frame_tx, mut in_frame_rx) = mpsc::channel(16);
        let reply = sample_window_reply();
        let expected_reply = reply.clone();
        rt_b.extension(winstream::WindowBridgeSlot::default)
            .set(Arc::new(MockWindowBridge {
                on_open: std::sync::Mutex::new(Some(Box::new(move |req| {
                    assert_eq!(req.window_id, "w-42");
                    Ok(winstream::BridgedWindowStream {
                        reply,
                        outbound: out_frame_rx,
                        inbound: in_frame_tx,
                    })
                }))),
            }));

        let store_a = mesh::store::Store::open(
            &dir_a.path().join("mesh.sqlite"),
            mesh::EngineId("init".into()),
        )
        .await
        .unwrap();
        let store_b = mesh::store::Store::open(
            &dir_b.path().join("mesh.sqlite"),
            mesh::EngineId("init".into()),
        )
        .await
        .unwrap();
        let net_a = mesh::net::Net::bind(
            mesh::net::BindOpts {
                secret: mesh::iroh::SecretKey::generate(),
                relay: String::new(),
                discovery: false,
                bind_addr: Some("127.0.0.1:0".parse().unwrap()),
                storm_frames_per_sec: 10_000,
                first_seen_ms: 1_000,
                vault: None,
                mdns: None,
            },
            store_a,
            "a".into(),
            mesh::HubPref::Eligible,
        )
        .await
        .unwrap();
        let net_b = mesh::net::Net::bind(
            mesh::net::BindOpts {
                secret: mesh::iroh::SecretKey::generate(),
                relay: String::new(),
                discovery: false,
                bind_addr: Some("127.0.0.1:0".parse().unwrap()),
                storm_frames_per_sec: 10_000,
                first_seen_ms: 1_000,
                vault: None,
                mdns: None,
            },
            store_b,
            "b".into(),
            mesh::HubPref::Eligible,
        )
        .await
        .unwrap();
        // Pair A and B via pairing string.
        let pairing = net_b.pairing_string().await;
        net_a.add_peer(&pairing).await.unwrap();

        // Install our `window_alpn_handler` on B.
        net_b.set_window_handler(window_alpn_handler(rt_b.clone()));

        // A dials B on ALPN_WINDOW.
        let conn = net_a
            .dial_window(&replica::PeerId(net_b.id.0.clone()))
            .await
            .expect("dial_window");
        let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await.unwrap();

        // Stream 0 handshake: WindowOpenReq -> WindowOpenAck::Ok.
        write_be_json(&mut ctrl_send, &sample_window_open_req())
            .await
            .unwrap();
        let ack: winstream::WindowOpenAck = read_be_json(&mut ctrl_recv, MAX_WINDOW_OPEN)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ack, winstream::WindowOpenAck::ok(expected_reply));

        // Client -> Server control message on Stream 0.
        write_be_json(
            &mut ctrl_send,
            &winstream::ClientControlMsg::Focus {
                pop_out: true,
                warp_to: Some(winstream::PointerTarget { x: 0.5, y: 0.5 }),
            },
        )
        .await
        .unwrap();
        let got_in = tokio::time::timeout(Duration::from_secs(5), in_frame_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let got_msg: winstream::ClientControlMsg = serde_json::from_slice(&got_in.payload).unwrap();
        assert_eq!(
            got_msg,
            winstream::ClientControlMsg::Focus {
                pop_out: true,
                warp_to: Some(winstream::PointerTarget { x: 0.5, y: 0.5 }),
            }
        );

        // Server -> Client GOP 1 (VideoConfig + VideoKey) on uni stream #1.
        let cfg = winstream::Frame::video_config(
            winstream::FrameHeader::control(winstream::FrameType::VideoConfig, 0),
            &winstream::VideoConfigPayload {
                codec: "avc1.640028".to_owned(),
                extradata: vec![1, 2, 3],
            },
        )
        .unwrap();
        let key1 = media_frame(winstream::FrameType::VideoKey, 1, 1, vec![0x11; 24]);
        out_frame_tx.send(cfg.clone()).await.unwrap();
        out_frame_tx.send(key1.clone()).await.unwrap();

        let mut uni1 = tokio::time::timeout(Duration::from_secs(5), conn.accept_uni())
            .await
            .unwrap()
            .unwrap();
        let read_frame = async |rx: &mut mesh::iroh::endpoint::RecvStream| -> winstream::Frame {
            let mut hdr_buf = [0u8; winstream::HEADER_LEN];
            rx.read_exact(&mut hdr_buf).await.unwrap();
            let hdr = winstream::FrameHeader::decode(&hdr_buf).unwrap();
            let mut body = vec![0u8; hdr.payload_len as usize];
            rx.read_exact(&mut body).await.unwrap();
            winstream::Frame::new(hdr, body).unwrap()
        };
        assert_eq!(read_frame(&mut uni1).await, cfg);
        assert_eq!(read_frame(&mut uni1).await, key1);

        // Server -> Client GOP 2 (VideoKey gop_id=2) resets uni1 and opens uni2!
        let key2 = media_frame(winstream::FrameType::VideoKey, 2, 2, vec![0x22; 24]);
        out_frame_tx.send(key2.clone()).await.unwrap();

        let uni1_reset = tokio::time::timeout(Duration::from_secs(5), uni1.read_to_end(64))
            .await
            .expect("uni1 reset timeout");
        assert!(
            uni1_reset.is_err(),
            "expected reset on superseded GOP 1 uni stream"
        );

        let mut uni2 = tokio::time::timeout(Duration::from_secs(5), conn.accept_uni())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(read_frame(&mut uni2).await, key2);

        // Server -> Client Closed on Stream 0.
        out_frame_tx
            .send(winstream::Frame::closed(winstream::REASON_WINDOW_CLOSED).unwrap())
            .await
            .unwrap();
        drop(out_frame_tx);

        let srv_msg: winstream::ServerControlMsg = tokio::time::timeout(
            Duration::from_secs(5),
            read_be_json(&mut ctrl_recv, MAX_WINDOW_CTRL),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert_eq!(
            srv_msg,
            winstream::ServerControlMsg::Closed(winstream::ClosedPayload {
                reason: winstream::REASON_WINDOW_CLOSED.to_owned(),
            })
        );

        net_a.shutdown().await;
        net_b.shutdown().await;
    }

    #[test]
    fn window_send_queue_coalesces_geometry_and_caps_control_frames() {
        let mut q = WindowSendQueue::default();

        let make_geom = |w: f64| {
            winstream::Frame::geometry(&winstream::GeometryPayload {
                logical_w: w,
                logical_h: 600.0,
                window_x: 0.0,
                window_y: 0.0,
                scale: 1.0,
                clamped: false,
                title: format!("win-{w}"),
                focused: false,
                control_mode: winstream::ControlMode::Pid,
                degraded_inplace: false,
                capabilities: winstream::WindowCapabilities {
                    background_input: true,
                    resize: true,
                    virtual_display: true,
                    take_control: true,
                    encoder: winstream::EncoderBackend::Videotoolbox,
                    platform: winstream::HostPlatform::Macos,
                },
            })
            .unwrap()
        };

        // Pushing 10 Geometry frames coalesces to a single latest Geometry.
        for i in 1..=10 {
            assert!(!q.push(make_geom(f64::from(i * 100))));
        }
        assert_eq!(q.control_count(), 1);
        let g = q.pop().unwrap();
        let gp: winstream::GeometryPayload = serde_json::from_slice(&g.payload).unwrap();
        assert_eq!(gp.logical_w, 1000.0);

        // Push a VideoConfig, then flood 200 Error frames, then Closed.
        let cfg = winstream::Frame::video_config(
            winstream::FrameHeader::control(winstream::FrameType::VideoConfig, 0),
            &winstream::VideoConfigPayload {
                codec: "avc1.640028".to_owned(),
                extradata: vec![1, 2, 3],
            },
        )
        .unwrap();
        assert!(!q.push(cfg));
        for i in 0..200 {
            assert!(!q.push(winstream::Frame::error(format!("err-{i}"), true).unwrap()));
        }
        assert!(!q.push(winstream::Frame::closed(winstream::REASON_WINDOW_CLOSED).unwrap()));

        assert_eq!(q.control_count(), MAX_WINDOW_CONTROL_FRAMES);
        let mut drained = Vec::new();
        while let Some(f) = q.pop() {
            drained.push(f.header.frame_type);
        }
        assert_eq!(drained.len(), MAX_WINDOW_CONTROL_FRAMES);
        assert!(
            drained.contains(&winstream::FrameType::VideoConfig),
            "VideoConfig must be preserved over Error flood"
        );
        assert_eq!(
            drained.last(),
            Some(&winstream::FrameType::Closed),
            "Closed must be preserved at tail"
        );
    }

    /// 241 review fix 4: live conn sets `v2_confirmed_ms` on v2 pairing commit and on first
    /// completed v2 session, refusing subsequent link-1 IK with `CLOSE_REFUSED`, while allowing
    /// an unconfirmed device that paired via link-1 with `mlkem_pub` to complete one link-1
    /// session and receive `SessionHello.mlkem_pub`.
    #[tokio::test]
    async fn live_conn_confirms_v2_on_pairing_and_first_session_and_refuses_downgrade() {
        use crate::initiator;
        use crate::mesh_uplink::testing;

        let (hpriv, _) = keypair();
        let mesh = Identity::from_private_and_mlkem(hpriv, &[0x42u8; 64]);
        let ctx = testing::ctx("ws://x", Some(mesh.clone()), Some(mesh.clone()));
        dispatch_with_info(&ctx);
        let mesh_pk = *mesh.mlkem_public().unwrap();

        // A. Device 1 pairs over v2 (kind 0x02) on the engine uplink.
        let psk1 = [0x11u8; 32];
        ctx.lock().pairing = Some(crate::pairing::Pending {
            key: String::new(),
            secret: psk1,
            expires_at_ms: now_ms() + 60_000,
        });
        let (d1priv, _) = keypair();
        let dev1 = Identity::from_private_and_mlkem(d1priv, &[0x11u8; 64]);
        let (hs1, msg1) = initiator::pair_v2(
            &dev1,
            &mesh.public,
            &mesh_pk,
            &psk1,
            &PairHello {
                name: "V2 Phone".into(),
                platform: "ios".into(),
                pending: None,
                mlkem_pub: Some(dev1.mlkem.as_ref().unwrap().public_b64()),
                mldsa_pub: None,
            },
        )
        .unwrap();

        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let cancel = CancellationToken::new();
        ctx.lock().conns.insert(
            1,
            ConnHandle {
                device: None,
                pending_key: None,
                inbound: in_tx.clone(),
                cancel: cancel.clone(),
            },
        );
        tokio::spawn(run(Conn {
            ctx: ctx.clone(),
            id: 1,
            inbound: in_rx,
            out: out_tx,
            cancel,
        }));
        in_tx.send(Bytes::from(msg1)).await.unwrap();
        let (op, _, msg2) = frame(&mut out_rx).await;
        assert_eq!(op, uplink::OP_DATA);
        let (mut t1, _) = initiator::finish(hs1, &msg2).unwrap();
        let mut buf = vec![0u8; MAX_MSG];
        let req = br#"{"jsonrpc":"2.0","id":1,"method":"info","params":[]}"#;
        for rec in split(req) {
            let n = t1.write_message(&rec, &mut buf).unwrap();
            in_tx.send(Bytes::copy_from_slice(&buf[..n])).await.unwrap();
        }
        let _ = device_recv(&mut t1, &mut out_rx).await;
        assert!(
            ctx.lock().devices.is_v2_confirmed(&dev1.public),
            "v2 pairing must set v2_confirmed_ms"
        );
        ctx.lock().conns.remove(&1);

        // Device 1 attempting link-1 IK is refused with CLOSE_REFUSED.
        let mut out_down = mesh_conn(&ctx, 2);
        let (_, v1_msg1) = initiator::session(&dev1, &mesh.public, 0).unwrap();
        data(&ctx, 2, &v1_msg1).await;
        assert_eq!(
            frame(&mut out_down).await,
            (uplink::OP_CLOSE, 2, Bytes::from_static(&[CLOSE_REFUSED]))
        );

        // B. Device 2 has mlkem_pub stored (as after a #1 pairing) but v2_confirmed_ms = None.
        let (d2priv, _) = keypair();
        let dev2 = Identity::from_private_and_mlkem(d2priv, &[0x22u8; 64]);
        ctx.lock().devices.insert(Row {
            id: device_id(&dev2.public),
            key: dev2.public,
            name: "Upgrading Phone".into(),
            platform: "ios".into(),
            paired_at_ms: 1,
            last_seen_ms: 0,
            revoked_ms: None,
            push: None,
            widget_push: None,
            mlkem_pub: Some(dev2.mlkem.as_ref().unwrap().public_b64()),
            v2_confirmed_ms: None,
            mldsa_pub: None,
            v3_confirmed_ms: None,
        });

        // Unconfirmed device 2 still gets link-1 + SessionHello.mlkem_pub.
        let mut out_v1 = mesh_conn(&ctx, 3);
        let (hs2_v1, msg1_v1) = initiator::session(&dev2, &mesh.public, 0).unwrap();
        data(&ctx, 3, &msg1_v1).await;
        let (op, _, msg2_v1) = frame(&mut out_v1).await;
        assert_eq!(op, uplink::OP_DATA);
        let (_, hello_bytes) = initiator::finish(hs2_v1, &msg2_v1).unwrap();
        let hello: serde_json::Value = serde_json::from_slice(&hello_bytes).unwrap();
        assert_eq!(
            hello["mlkem_pub"].as_str(),
            Some(mesh.mlkem.as_ref().unwrap().public_b64().as_str())
        );
        assert!(!ctx.lock().devices.is_v2_confirmed(&dev2.public));
        ctx.lock().mesh_conns.remove(&3);

        // Device 2 completes its first v2 session -> v2_confirmed_ms is set.
        let mut out_v2 = mesh_conn(&ctx, 4);
        let (hs2_v2, msg1_v2) = initiator::session_v2(&dev2, &mesh.public, &mesh_pk, 0).unwrap();
        data(&ctx, 4, &msg1_v2).await;
        let (op, _, msg2_v2) = frame(&mut out_v2).await;
        assert_eq!(op, uplink::OP_DATA);
        let (mut t2, _) = initiator::finish(hs2_v2, &msg2_v2).unwrap();
        device_send(
            &ctx,
            4,
            &mut t2,
            r#"{"jsonrpc":"2.0","id":2,"method":"info","params":[]}"#,
        )
        .await;
        let _ = device_recv(&mut t2, &mut out_v2).await;
        assert!(
            ctx.lock().devices.is_v2_confirmed(&dev2.public),
            "first completed v2 session must set v2_confirmed_ms"
        );
        ctx.lock().mesh_conns.remove(&4);

        // Now Device 2 attempting link-1 IK is refused with CLOSE_REFUSED.
        let mut out_down2 = mesh_conn(&ctx, 5);
        let (_, msg1_down2) = initiator::session(&dev2, &mesh.public, 0).unwrap();
        data(&ctx, 5, &msg1_down2).await;
        assert_eq!(
            frame(&mut out_down2).await,
            (uplink::OP_CLOSE, 5, Bytes::from_static(&[CLOSE_REFUSED]))
        );
    }
}
