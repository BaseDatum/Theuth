//! Signed records of §5.7: the mesh [`Delegation`], the [`Rekey`] and the edge's [`Retire`] notice (§5.5).
//!
//! Every record is postcard-encoded into `body`; v1 signatures are Ed25519 (`iroh_base`) over a v1
//! domain-separation tag followed by `body`, and v2 signatures (design 241 §3.2) are hybrid AND
//! Ed25519 + ML-DSA-65 (`pqsig`) over a v2 domain-separation tag followed by `body`. On the wire
//! `body` and the signatures are base64url, so the verifier checks exactly the bytes that were
//! signed and never re-encodes.

use iroh_base::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

use crate::b64;
use crate::error::ErrorCode;
use crate::limits::{DELEGATION_SKEW_MS, DELEGATION_TTL_MS};

/// Tag of v1 [`Delegation`] signatures (§5.7).
pub const DELEGATION_TAG: &[u8] = b"theuth/share/delegation/1\0";
/// Tag of v2 hybrid [`Delegation`] signatures (design 241 §3.2).
pub const DELEGATION_TAG_V2: &[u8] = b"theuth/share/delegation/2\0";
/// Tag of v1 [`Rekey`] signatures (§5.7: "under their own tags").
pub const REKEY_TAG: &[u8] = b"theuth/share/rekey/1\0";
/// Tag of v2 hybrid [`Rekey`] signatures (design 241 §3.2).
pub const REKEY_TAG_V2: &[u8] = b"theuth/share/rekey/2\0";
/// Tag of v1 [`Retire`] signatures (§5.5; the design names no tag, this follows the scheme).
pub const RETIRE_TAG: &[u8] = b"theuth/share/retire/1\0";
/// Tag of v2 hybrid [`Retire`] signatures (design 241 §3.2).
pub const RETIRE_TAG_V2: &[u8] = b"theuth/share/retire/2\0";

/// One algorithm-tagged signature inside a v2 envelope (design 241 §3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlgSig {
    /// Signature algorithm (`"ed25519"` or `"ml-dsa-65"`).
    pub alg: pqsig::SigAlg,
    /// Raw signature bytes (64 B for Ed25519, 3,309 B for ML-DSA-65), base64url on the wire.
    #[serde(with = "b64::bytes")]
    pub sig: Vec<u8>,
}

/// Signed envelope for [`Delegation`] and [`Retire`]:
/// - v1 serializes as `{body, sig}` (wire-identical to pre-PQ builds).
/// - v2 serializes as `{body, sigs}` with hybrid AND `[Ed25519, MlDsa65]` (design 241 §3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    /// postcard bytes of the record.
    #[serde(with = "b64::bytes")]
    pub body: Vec<u8>,
    /// Present on v1 envelopes: Ed25519 over `<tag>/1\0 ‖ body`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "b64::opt_array"
    )]
    pub sig: Option<[u8; 64]>,
    /// Present on v2 envelopes: algorithm-agile signatures over `<tag>/2\0 ‖ body`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sigs: Vec<AlgSig>,
}

impl Signed {
    /// Whether this envelope carries a v2 signature list (and no legacy v1 `sig`).
    pub fn is_v2(&self) -> bool {
        self.sig.is_none() && !self.sigs.is_empty()
    }
}

fn message(tag: &[u8], body: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(tag.len() + body.len());
    m.extend_from_slice(tag);
    m.extend_from_slice(body);
    m
}

fn sign_raw(tag: &[u8], body: &[u8], key: &SecretKey) -> [u8; 64] {
    key.sign(&message(tag, body)).to_bytes()
}

fn verify_raw(tag: &[u8], body: &[u8], sig: &[u8; 64], key: &PublicKey) -> bool {
    key.verify(&message(tag, body), &Signature::from_bytes(sig))
        .is_ok()
}

fn sign_v2_sigs(
    tag: &[u8],
    body: &[u8],
    ed_key: &SecretKey,
    pq_key: Option<&pqsig::SigningKey>,
) -> Vec<AlgSig> {
    let mut sigs = Vec::with_capacity(if pq_key.is_some() { 2 } else { 1 });
    sigs.push(AlgSig {
        alg: pqsig::SigAlg::Ed25519,
        sig: sign_raw(tag, body, ed_key).to_vec(),
    });
    if let Some(pq) = pq_key {
        sigs.push(AlgSig {
            alg: pqsig::SigAlg::MlDsa65,
            sig: pq.sign_tagged(tag, body).to_bytes().to_vec(),
        });
    }
    sigs
}

/// Hybrid AND verification for a v2 `AlgSig` list:
/// - rejects duplicate algorithms,
/// - always requires a valid Ed25519 signature under `ed_pk`,
/// - when `pq_pk` is `Some`, requires a valid ML-DSA-65 signature under `pq_pk`,
/// - when `pq_pk` is `None`, forbids an unexpected ML-DSA-65 signature.
fn verify_v2_sigs(
    tag: &[u8],
    body: &[u8],
    sigs: &[AlgSig],
    ed_pk: &PublicKey,
    pq_pk: Option<&pqsig::VerifyingKey>,
) -> bool {
    let mut ed_sig: Option<[u8; 64]> = None;
    let mut pq_sig: Option<pqsig::Signature> = None;
    for entry in sigs {
        match entry.alg {
            pqsig::SigAlg::Ed25519 => {
                if ed_sig.is_some() {
                    return false;
                }
                let Ok(arr) = <[u8; 64]>::try_from(entry.sig.as_slice()) else {
                    return false;
                };
                ed_sig = Some(arr);
            }
            pqsig::SigAlg::MlDsa65 => {
                if pq_sig.is_some() {
                    return false;
                }
                let Ok(sig) = pqsig::Signature::from_bytes(&entry.sig) else {
                    return false;
                };
                pq_sig = Some(sig);
            }
        }
    }
    let Some(ed) = ed_sig else {
        return false;
    };
    if !verify_raw(tag, body, &ed, ed_pk) {
        return false;
    }
    match (pq_pk, pq_sig) {
        (Some(vk), Some(sig)) => vk.verify_tagged(tag, body, &sig).is_ok(),
        (None, None) => true,
        _ => false,
    }
}

fn encode<T: Serialize>(v: &T) -> Vec<u8> {
    postcard::to_stdvec(v).expect("postcard encoding of an in-memory record cannot fail")
}

fn decode_exact<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Option<T> {
    let (v, rest) = postcard::take_from_bytes(body).ok()?;
    rest.is_empty().then_some(v)
}

mod opt_pq_pk {
    use super::*;

    pub fn serialize<S: Serializer>(
        v: &Option<pqsig::VerifyingKey>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match v {
            Some(vk) => s.serialize_str(&vk.to_b64url()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<pqsig::VerifyingKey>, D::Error> {
        let Some(s) = Option::<String>::deserialize(d)? else {
            return Ok(None);
        };
        pqsig::VerifyingKey::from_b64url(&s)
            .map(Some)
            .map_err(D::Error::custom)
    }
}

/// The edge's own identity, what a delegation or rekey must name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeIdentity {
    /// The edge's endpoint id.
    pub edge: PublicKey,
    /// `D`.
    pub domain: String,
}

/// A mesh delegation: the mesh share key lets one engine key act for the mesh at one edge for ≤ 24 h (§5.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delegation {
    /// Record version: [`Delegation::VERSION`] (1) or [`Delegation::VERSION_V2`] (2).
    pub v: u8,
    /// `D`, from `GET /v1/info`.
    pub domain: String,
    /// The edge's endpoint id: good at this edge only.
    pub edge: PublicKey,
    /// The mesh id (public half of `mesh/share_key`).
    pub mesh: PublicKey,
    /// The engine's iroh endpoint id; must equal the QUIC peer.
    pub engine: PublicKey,
    /// `min(holder clock, edge now_ms)`.
    pub issued_ms: u64,
    /// `issued_ms + 24 h`.
    pub expires_ms: u64,
    /// Present on v2 delegations (`v == 2`): the mesh's ML-DSA-65 verifying key (design 241 §3.2).
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_pq_pk")]
    pub mesh_pq: Option<pqsig::VerifyingKey>,
}

/// Wire-exact postcard layout of v1 [`Delegation`].
#[derive(Serialize, Deserialize)]
struct DelegationWireV1 {
    v: u8,
    domain: String,
    edge: PublicKey,
    mesh: PublicKey,
    engine: PublicKey,
    issued_ms: u64,
    expires_ms: u64,
}

/// Postcard layout of v2 [`Delegation`] carrying `mesh_pq` (1,952 bytes).
#[derive(Serialize, Deserialize)]
struct DelegationWireV2 {
    v: u8,
    domain: String,
    edge: PublicKey,
    mesh: PublicKey,
    engine: PublicKey,
    issued_ms: u64,
    expires_ms: u64,
    mesh_pq: Vec<u8>,
}

/// Why a delegation is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DelegationError {
    /// `body` is not a postcard `Delegation`.
    #[error("delegation body does not decode")]
    Decode,
    /// `v` is neither 1 nor 2.
    #[error("delegation version {0} unsupported")]
    Version(u8),
    /// Signing key is not the delegation's `mesh` / `mesh_pq`.
    #[error("signing key is not the delegation's mesh key")]
    KeyMismatch,
    /// Signature does not verify under `mesh` (and `mesh_pq` for v2).
    #[error("delegation signature does not verify")]
    BadSignature,
    /// `engine` is not the QUIC peer.
    #[error("delegation engine is not the connected peer")]
    EngineNotPeer,
    /// `edge` is not this edge.
    #[error("delegation is for another edge")]
    WrongEdge,
    /// `domain` is not this edge's.
    #[error("delegation is for another domain")]
    WrongDomain,
    /// `expires_ms ≤ issued_ms` or the lifetime exceeds `delegation_max_ttl`.
    #[error("delegation lifetime invalid or above the edge's maximum")]
    Lifetime,
    /// `now < issued_ms − 5 min`.
    #[error("delegation not yet valid (edge now {now_ms})")]
    NotYetValid {
        /// Edge clock.
        now_ms: u64,
    },
    /// `now ≥ expires_ms`.
    #[error("delegation expired (edge now {now_ms})")]
    Expired {
        /// Edge clock.
        now_ms: u64,
    },
}

impl DelegationError {
    /// The `403` code the edge answers with (§5.3); clock errors also carry `now_ms` ([`Self::now_ms`]).
    pub fn code(&self) -> ErrorCode {
        match self {
            DelegationError::NotYetValid { .. } => ErrorCode::DelegationNotYetValid,
            DelegationError::Expired { .. } => ErrorCode::DelegationExpired,
            _ => ErrorCode::BadDelegation,
        }
    }

    /// The edge clock for the two clock codes.
    pub fn now_ms(&self) -> Option<u64> {
        match self {
            DelegationError::NotYetValid { now_ms } | DelegationError::Expired { now_ms } => {
                Some(*now_ms)
            }
            _ => None,
        }
    }
}

impl Delegation {
    /// Classical v1 record version (Ed25519-only).
    pub const VERSION: u8 = 1;
    /// Hybrid v2 record version (Ed25519 + ML-DSA-65, design 241 §3.2).
    pub const VERSION_V2: u8 = 2;

    /// The lease holder's v1 delegation: `issued_ms = min(holder_now_ms, edge_now_ms)`, lifetime 24 h (§5.7).
    pub fn new(
        domain: impl Into<String>,
        edge: PublicKey,
        mesh: PublicKey,
        engine: PublicKey,
        holder_now_ms: u64,
        edge_now_ms: u64,
    ) -> Self {
        let issued_ms = holder_now_ms.min(edge_now_ms);
        Delegation {
            v: Self::VERSION,
            domain: domain.into(),
            edge,
            mesh,
            engine,
            issued_ms,
            expires_ms: issued_ms + DELEGATION_TTL_MS,
            mesh_pq: None,
        }
    }

    /// The lease holder's v2 hybrid delegation embedding `mesh_pq` (design 241 §3.2).
    pub fn new_v2(
        domain: impl Into<String>,
        edge: PublicKey,
        mesh: PublicKey,
        mesh_pq: pqsig::VerifyingKey,
        engine: PublicKey,
        holder_now_ms: u64,
        edge_now_ms: u64,
    ) -> Self {
        let issued_ms = holder_now_ms.min(edge_now_ms);
        Delegation {
            v: Self::VERSION_V2,
            domain: domain.into(),
            edge,
            mesh,
            engine,
            issued_ms,
            expires_ms: issued_ms + DELEGATION_TTL_MS,
            mesh_pq: Some(mesh_pq),
        }
    }

    /// Signs a v1 delegation with `mesh/share_key`, which must be this delegation's `mesh`.
    pub fn sign(&self, mesh_key: &SecretKey) -> Result<Signed, DelegationError> {
        if self.v != Self::VERSION {
            return Err(DelegationError::Version(self.v));
        }
        if mesh_key.public() != self.mesh || self.mesh_pq.is_some() {
            return Err(DelegationError::KeyMismatch);
        }
        let body = encode(&DelegationWireV1 {
            v: self.v,
            domain: self.domain.clone(),
            edge: self.edge,
            mesh: self.mesh,
            engine: self.engine,
            issued_ms: self.issued_ms,
            expires_ms: self.expires_ms,
        });
        let sig = sign_raw(DELEGATION_TAG, &body, mesh_key);
        Ok(Signed {
            body,
            sig: Some(sig),
            sigs: Vec::new(),
        })
    }

    /// Signs a v2 hybrid delegation with both `mesh/share_key` and `mesh/share_key_mldsa`.
    pub fn sign_v2(
        &self,
        mesh_key: &SecretKey,
        mesh_pq_key: &pqsig::SigningKey,
    ) -> Result<Signed, DelegationError> {
        if self.v != Self::VERSION_V2 {
            return Err(DelegationError::Version(self.v));
        }
        let Some(ref want_pq) = self.mesh_pq else {
            return Err(DelegationError::KeyMismatch);
        };
        if mesh_key.public() != self.mesh || *want_pq != mesh_pq_key.verifying_key() {
            return Err(DelegationError::KeyMismatch);
        }
        let body = encode(&DelegationWireV2 {
            v: self.v,
            domain: self.domain.clone(),
            edge: self.edge,
            mesh: self.mesh,
            engine: self.engine,
            issued_ms: self.issued_ms,
            expires_ms: self.expires_ms,
            mesh_pq: want_pq.to_bytes().to_vec(),
        });
        let sigs = sign_v2_sigs(DELEGATION_TAG_V2, &body, mesh_key, Some(mesh_pq_key));
        Ok(Signed {
            body,
            sig: None,
            sigs,
        })
    }

    /// Decodes and checks the signature(s) under the body's `mesh` (and `mesh_pq` for v2),
    /// without the edge's context (the client reading its own delegation, or the first step of [`Self::verify`]).
    pub fn open(signed: &Signed) -> Result<Delegation, DelegationError> {
        let version = *signed.body.first().ok_or(DelegationError::Decode)?;
        match version {
            Self::VERSION => {
                let w: DelegationWireV1 =
                    decode_exact(&signed.body).ok_or(DelegationError::Decode)?;
                let (Some(sig), true) = (signed.sig, signed.sigs.is_empty()) else {
                    return Err(DelegationError::BadSignature);
                };
                if !verify_raw(DELEGATION_TAG, &signed.body, &sig, &w.mesh) {
                    return Err(DelegationError::BadSignature);
                }
                Ok(Delegation {
                    v: w.v,
                    domain: w.domain,
                    edge: w.edge,
                    mesh: w.mesh,
                    engine: w.engine,
                    issued_ms: w.issued_ms,
                    expires_ms: w.expires_ms,
                    mesh_pq: None,
                })
            }
            Self::VERSION_V2 => {
                let w: DelegationWireV2 =
                    decode_exact(&signed.body).ok_or(DelegationError::Decode)?;
                let mesh_pq = pqsig::VerifyingKey::from_bytes(&w.mesh_pq)
                    .map_err(|_| DelegationError::Decode)?;
                if signed.sig.is_some() || signed.sigs.is_empty() {
                    return Err(DelegationError::BadSignature);
                }
                if !verify_v2_sigs(
                    DELEGATION_TAG_V2,
                    &signed.body,
                    &signed.sigs,
                    &w.mesh,
                    Some(&mesh_pq),
                ) {
                    return Err(DelegationError::BadSignature);
                }
                Ok(Delegation {
                    v: w.v,
                    domain: w.domain,
                    edge: w.edge,
                    mesh: w.mesh,
                    engine: w.engine,
                    issued_ms: w.issued_ms,
                    expires_ms: w.expires_ms,
                    mesh_pq: Some(mesh_pq),
                })
            }
            other => Err(DelegationError::Version(other)),
        }
    }

    /// The edge's check on `hello` (§5.7): signature(s) under `mesh` (+ `mesh_pq` for v2); `engine` equals
    /// the QUIC `peer`; `edge` and `domain` are the edge's own; `expires_ms − issued_ms ≤ max_ttl_ms`;
    /// `issued_ms − 5 min ≤ now < expires_ms`. Ban, PQ-pin anti-downgrade, rekey, revoke and engine-count
    /// checks need the edge's state and are the caller's.
    pub fn verify(
        signed: &Signed,
        peer: &PublicKey,
        edge: &EdgeIdentity,
        now_ms: u64,
        max_ttl_ms: u64,
    ) -> Result<Delegation, DelegationError> {
        let d = Self::open(signed)?;
        if d.engine != *peer {
            return Err(DelegationError::EngineNotPeer);
        }
        if d.edge != edge.edge {
            return Err(DelegationError::WrongEdge);
        }
        if d.domain != edge.domain {
            return Err(DelegationError::WrongDomain);
        }
        if d.expires_ms <= d.issued_ms || d.expires_ms - d.issued_ms > max_ttl_ms {
            return Err(DelegationError::Lifetime);
        }
        if now_ms < d.issued_ms.saturating_sub(DELEGATION_SKEW_MS) {
            return Err(DelegationError::NotYetValid { now_ms });
        }
        if now_ms >= d.expires_ms {
            return Err(DelegationError::Expired { now_ms });
        }
        Ok(d)
    }

    /// `holder − edge` in ms; the client shows "The clock on <machine> is off by N min" when
    /// [`Self::clock_off`] (§5.7).
    pub fn clock_skew_ms(holder_now_ms: u64, edge_now_ms: u64) -> i64 {
        holder_now_ms as i64 - edge_now_ms as i64
    }

    /// `|holder − edge| > 5 min`.
    pub fn clock_off(holder_now_ms: u64, edge_now_ms: u64) -> bool {
        holder_now_ms.abs_diff(edge_now_ms) > crate::limits::CLOCK_WARN_MS
    }
}

/// A mesh rekey (§5.7): every name, quota, invite and route of `old` moves to `new`; `revoke` *replaces* the mesh's
/// revoke list. Signed by both keys (and their ML-DSA-65 siblings on v2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rekey {
    /// Record version: [`Rekey::VERSION`] (1) or [`Rekey::VERSION_V2`] (2).
    pub v: u8,
    /// `D`.
    pub domain: String,
    /// The edge's endpoint id.
    pub edge: PublicKey,
    /// The current mesh id at the edge.
    pub old: PublicKey,
    /// The settled new mesh id.
    pub new: PublicKey,
    /// The mesh's revoke list after the rekey.
    pub revoke: Vec<PublicKey>,
    /// Holder clock.
    pub issued_ms: u64,
    /// Present on v2 rekeys when `old` had a PQ key pinned (`v == 2`).
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_pq_pk")]
    pub old_pq: Option<pqsig::VerifyingKey>,
    /// Present on v2 rekeys (`v == 2`): the settled new mesh ML-DSA-65 verifying key.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_pq_pk")]
    pub new_pq: Option<pqsig::VerifyingKey>,
}

/// Wire-exact postcard layout of v1 [`Rekey`].
#[derive(Serialize, Deserialize)]
struct RekeyWireV1 {
    v: u8,
    domain: String,
    edge: PublicKey,
    old: PublicKey,
    new: PublicKey,
    revoke: Vec<PublicKey>,
    issued_ms: u64,
}

/// Postcard layout of v2 [`Rekey`] carrying `old_pq` and `new_pq`.
#[derive(Serialize, Deserialize)]
struct RekeyWireV2 {
    v: u8,
    domain: String,
    edge: PublicKey,
    old: PublicKey,
    new: PublicKey,
    revoke: Vec<PublicKey>,
    issued_ms: u64,
    old_pq: Option<Vec<u8>>,
    new_pq: Vec<u8>,
}

/// `POST /v1/mesh/rekey` body:
/// - v1 serializes as `{body, sig_old, sig_new}` (wire-identical to pre-PQ builds).
/// - v2 serializes as `{body, sigs_old, sigs_new}` (design 241 §3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedRekey {
    /// postcard bytes of the [`Rekey`].
    #[serde(with = "b64::bytes")]
    pub body: Vec<u8>,
    /// Present on v1: by `old`, over `REKEY_TAG ‖ body`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "b64::opt_array"
    )]
    pub sig_old: Option<[u8; 64]>,
    /// Present on v1: by `new`, over `REKEY_TAG ‖ body`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "b64::opt_array"
    )]
    pub sig_new: Option<[u8; 64]>,
    /// Present on v2: by `old` (+ `old_pq` when set), over `REKEY_TAG_V2 ‖ body`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sigs_old: Vec<AlgSig>,
    /// Present on v2: by `new` + `new_pq`, over `REKEY_TAG_V2 ‖ body`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sigs_new: Vec<AlgSig>,
}

impl SignedRekey {
    /// Whether this envelope carries v2 signature lists (and no legacy v1 `sig_old`/`sig_new`).
    pub fn is_v2(&self) -> bool {
        self.sig_old.is_none()
            && self.sig_new.is_none()
            && !self.sigs_old.is_empty()
            && !self.sigs_new.is_empty()
    }
}

/// Why a rekey is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RekeyError {
    /// `body` is not a postcard `Rekey`.
    #[error("rekey body does not decode")]
    Decode,
    /// `v` is neither 1 nor 2.
    #[error("rekey version {0} unsupported")]
    Version(u8),
    /// A signing key does not match `old`, `old_pq`, `new`, or `new_pq`.
    #[error("signing keys do not match old and new")]
    KeyMismatch,
    /// `old == new`.
    #[error("rekey to the same key")]
    SameKey,
    /// For another edge.
    #[error("rekey is for another edge")]
    WrongEdge,
    /// For another domain.
    #[error("rekey is for another domain")]
    WrongDomain,
    /// `sig_old` / `sigs_old` does not verify under `old` (+ `old_pq`).
    #[error("old-key signature does not verify")]
    BadOldSignature,
    /// `sig_new` / `sigs_new` does not verify under `new` (+ `new_pq`).
    #[error("new-key signature does not verify")]
    BadNewSignature,
}

impl RekeyError {
    /// `403 bad_signature` for signature failures, `400 invalid` otherwise.
    pub fn code(&self) -> ErrorCode {
        match self {
            RekeyError::BadOldSignature | RekeyError::BadNewSignature => ErrorCode::BadSignature,
            _ => ErrorCode::Invalid,
        }
    }
}

impl Rekey {
    /// Classical v1 record version (Ed25519-only).
    pub const VERSION: u8 = 1;
    /// Hybrid v2 record version (Ed25519 + ML-DSA-65, design 241 §3.2).
    pub const VERSION_V2: u8 = 2;

    /// Signs a v1 rekey with the old and the new Ed25519 mesh share keys.
    pub fn sign(&self, old: &SecretKey, new: &SecretKey) -> Result<SignedRekey, RekeyError> {
        if self.v != Self::VERSION {
            return Err(RekeyError::Version(self.v));
        }
        if old.public() != self.old
            || new.public() != self.new
            || self.old_pq.is_some()
            || self.new_pq.is_some()
        {
            return Err(RekeyError::KeyMismatch);
        }
        let body = encode(&RekeyWireV1 {
            v: self.v,
            domain: self.domain.clone(),
            edge: self.edge,
            old: self.old,
            new: self.new,
            revoke: self.revoke.clone(),
            issued_ms: self.issued_ms,
        });
        Ok(SignedRekey {
            sig_old: Some(sign_raw(REKEY_TAG, &body, old)),
            sig_new: Some(sign_raw(REKEY_TAG, &body, new)),
            sigs_old: Vec::new(),
            sigs_new: Vec::new(),
            body,
        })
    }

    /// Signs a v2 hybrid rekey with `old` (+ optional `old_pq`) and `new` + `new_pq`.
    pub fn sign_v2(
        &self,
        old: &SecretKey,
        old_pq: Option<&pqsig::SigningKey>,
        new: &SecretKey,
        new_pq: &pqsig::SigningKey,
    ) -> Result<SignedRekey, RekeyError> {
        if self.v != Self::VERSION_V2 {
            return Err(RekeyError::Version(self.v));
        }
        let Some(ref want_new_pq) = self.new_pq else {
            return Err(RekeyError::KeyMismatch);
        };
        if old.public() != self.old
            || new.public() != self.new
            || *want_new_pq != new_pq.verifying_key()
        {
            return Err(RekeyError::KeyMismatch);
        }
        match (&self.old_pq, old_pq) {
            (Some(want), Some(sk)) if *want == sk.verifying_key() => {}
            (None, None) => {}
            _ => return Err(RekeyError::KeyMismatch),
        }
        let body = encode(&RekeyWireV2 {
            v: self.v,
            domain: self.domain.clone(),
            edge: self.edge,
            old: self.old,
            new: self.new,
            revoke: self.revoke.clone(),
            issued_ms: self.issued_ms,
            old_pq: self.old_pq.as_ref().map(|vk| vk.to_bytes().to_vec()),
            new_pq: want_new_pq.to_bytes().to_vec(),
        });
        let sigs_old = sign_v2_sigs(REKEY_TAG_V2, &body, old, old_pq);
        let sigs_new = sign_v2_sigs(REKEY_TAG_V2, &body, new, Some(new_pq));
        Ok(SignedRekey {
            body,
            sig_old: None,
            sig_new: None,
            sigs_old,
            sigs_new,
        })
    }

    /// The edge's stateless checks: decodes, names this edge and domain, `old ≠ new`, all required signatures verify.
    /// Whether `old` is the mesh's current id (else `409 mesh_rekeyed {to}`) and whether `old_pq` matches the pinned
    /// `meshes.mesh_pq` are the caller's state checks.
    pub fn verify(signed: &SignedRekey, edge: &EdgeIdentity) -> Result<Rekey, RekeyError> {
        let version = *signed.body.first().ok_or(RekeyError::Decode)?;
        match version {
            Self::VERSION => {
                let w: RekeyWireV1 = decode_exact(&signed.body).ok_or(RekeyError::Decode)?;
                if w.edge != edge.edge {
                    return Err(RekeyError::WrongEdge);
                }
                if w.domain != edge.domain {
                    return Err(RekeyError::WrongDomain);
                }
                if w.old == w.new {
                    return Err(RekeyError::SameKey);
                }
                let (Some(sig_old), true) = (signed.sig_old, signed.sigs_old.is_empty()) else {
                    return Err(RekeyError::BadOldSignature);
                };
                let (Some(sig_new), true) = (signed.sig_new, signed.sigs_new.is_empty()) else {
                    return Err(RekeyError::BadNewSignature);
                };
                if !verify_raw(REKEY_TAG, &signed.body, &sig_old, &w.old) {
                    return Err(RekeyError::BadOldSignature);
                }
                if !verify_raw(REKEY_TAG, &signed.body, &sig_new, &w.new) {
                    return Err(RekeyError::BadNewSignature);
                }
                Ok(Rekey {
                    v: w.v,
                    domain: w.domain,
                    edge: w.edge,
                    old: w.old,
                    new: w.new,
                    revoke: w.revoke,
                    issued_ms: w.issued_ms,
                    old_pq: None,
                    new_pq: None,
                })
            }
            Self::VERSION_V2 => {
                let w: RekeyWireV2 = decode_exact(&signed.body).ok_or(RekeyError::Decode)?;
                let old_pq = w
                    .old_pq
                    .as_deref()
                    .map(pqsig::VerifyingKey::from_bytes)
                    .transpose()
                    .map_err(|_| RekeyError::Decode)?;
                let new_pq =
                    pqsig::VerifyingKey::from_bytes(&w.new_pq).map_err(|_| RekeyError::Decode)?;
                if w.edge != edge.edge {
                    return Err(RekeyError::WrongEdge);
                }
                if w.domain != edge.domain {
                    return Err(RekeyError::WrongDomain);
                }
                if w.old == w.new {
                    return Err(RekeyError::SameKey);
                }
                if signed.sig_old.is_some() || signed.sigs_old.is_empty() {
                    return Err(RekeyError::BadOldSignature);
                }
                if signed.sig_new.is_some() || signed.sigs_new.is_empty() {
                    return Err(RekeyError::BadNewSignature);
                }
                if !verify_v2_sigs(
                    REKEY_TAG_V2,
                    &signed.body,
                    &signed.sigs_old,
                    &w.old,
                    old_pq.as_ref(),
                ) {
                    return Err(RekeyError::BadOldSignature);
                }
                if !verify_v2_sigs(
                    REKEY_TAG_V2,
                    &signed.body,
                    &signed.sigs_new,
                    &w.new,
                    Some(&new_pq),
                ) {
                    return Err(RekeyError::BadNewSignature);
                }
                Ok(Rekey {
                    v: w.v,
                    domain: w.domain,
                    edge: w.edge,
                    old: w.old,
                    new: w.new,
                    revoke: w.revoke,
                    issued_ms: w.issued_ms,
                    old_pq,
                    new_pq: Some(new_pq),
                })
            }
            other => Err(RekeyError::Version(other)),
        }
    }
}

/// `welcome.retire`: an edge running on its standby key retires the old live key; clients never dial `retired`
/// again (§5.5). Signed by the standby key, which must be the connected edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retire {
    /// Record version: [`Retire::VERSION`] (1) or [`Retire::VERSION_V2`] (2).
    pub v: u8,
    /// The signing standby key, the edge now answering.
    pub edge: PublicKey,
    /// The retired live key.
    pub retired: PublicKey,
    /// Edge clock.
    pub issued_ms: u64,
    /// Present on v2 retire notices (`v == 2`): the signing standby edge's ML-DSA-65 verifying key.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_pq_pk")]
    pub edge_pq: Option<pqsig::VerifyingKey>,
}

/// Wire-exact postcard layout of v1 [`Retire`].
#[derive(Serialize, Deserialize)]
struct RetireWireV1 {
    v: u8,
    edge: PublicKey,
    retired: PublicKey,
    issued_ms: u64,
}

/// Postcard layout of v2 [`Retire`] carrying `edge_pq`.
#[derive(Serialize, Deserialize)]
struct RetireWireV2 {
    v: u8,
    edge: PublicKey,
    retired: PublicKey,
    issued_ms: u64,
    edge_pq: Vec<u8>,
}

/// Why a retire notice is ignored.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RetireError {
    /// Not a postcard `Retire`, or an unknown version.
    #[error("retire notice does not decode")]
    Decode,
    /// Signing key is not `edge` / `edge_pq`.
    #[error("signing key is not the retire notice's edge")]
    KeyMismatch,
    /// Signed by another edge than the connected one, or a signature fails.
    #[error("retire notice is not signed by the connected edge")]
    BadSignature,
    /// Verified, but the signer is not the pinned standby or `retired` is not the pinned live key.
    #[error("retire notice does not match the pinned keys")]
    NotPinned,
}

impl Retire {
    /// Classical v1 record version (Ed25519-only).
    pub const VERSION: u8 = 1;
    /// Hybrid v2 record version (Ed25519 + ML-DSA-65, design 241 §3.2).
    pub const VERSION_V2: u8 = 2;

    /// Build a v1 retire notice.
    pub fn new(edge: PublicKey, retired: PublicKey, issued_ms: u64) -> Self {
        Retire {
            v: Self::VERSION,
            edge,
            retired,
            issued_ms,
            edge_pq: None,
        }
    }

    /// Build a v2 hybrid retire notice carrying `edge_pq`.
    pub fn new_v2(
        edge: PublicKey,
        edge_pq: pqsig::VerifyingKey,
        retired: PublicKey,
        issued_ms: u64,
    ) -> Self {
        Retire {
            v: Self::VERSION_V2,
            edge,
            retired,
            issued_ms,
            edge_pq: Some(edge_pq),
        }
    }

    /// Signs a v1 retire notice with the standby Ed25519 key.
    pub fn sign(&self, standby: &SecretKey) -> Result<Signed, RetireError> {
        if self.v != Self::VERSION {
            return Err(RetireError::Decode);
        }
        if standby.public() != self.edge || self.edge_pq.is_some() {
            return Err(RetireError::KeyMismatch);
        }
        let body = encode(&RetireWireV1 {
            v: self.v,
            edge: self.edge,
            retired: self.retired,
            issued_ms: self.issued_ms,
        });
        let sig = sign_raw(RETIRE_TAG, &body, standby);
        Ok(Signed {
            body,
            sig: Some(sig),
            sigs: Vec::new(),
        })
    }

    /// Signs a v2 hybrid retire notice with the standby Ed25519 and ML-DSA-65 keys.
    pub fn sign_v2(
        &self,
        standby: &SecretKey,
        standby_pq: &pqsig::SigningKey,
    ) -> Result<Signed, RetireError> {
        if self.v != Self::VERSION_V2 {
            return Err(RetireError::Decode);
        }
        let Some(ref want_pq) = self.edge_pq else {
            return Err(RetireError::KeyMismatch);
        };
        if standby.public() != self.edge || *want_pq != standby_pq.verifying_key() {
            return Err(RetireError::KeyMismatch);
        }
        let body = encode(&RetireWireV2 {
            v: self.v,
            edge: self.edge,
            retired: self.retired,
            issued_ms: self.issued_ms,
            edge_pq: want_pq.to_bytes().to_vec(),
        });
        let sigs = sign_v2_sigs(RETIRE_TAG_V2, &body, standby, Some(standby_pq));
        Ok(Signed {
            body,
            sig: None,
            sigs,
        })
    }

    /// Accepts a notice only from the edge the client is connected to.
    pub fn verify(signed: &Signed, connected: &PublicKey) -> Result<Retire, RetireError> {
        let version = *signed.body.first().ok_or(RetireError::Decode)?;
        match version {
            Self::VERSION => {
                let w: RetireWireV1 = decode_exact(&signed.body).ok_or(RetireError::Decode)?;
                let (Some(sig), true) = (signed.sig, signed.sigs.is_empty()) else {
                    return Err(RetireError::BadSignature);
                };
                if w.edge != *connected || !verify_raw(RETIRE_TAG, &signed.body, &sig, connected) {
                    return Err(RetireError::BadSignature);
                }
                Ok(Retire {
                    v: w.v,
                    edge: w.edge,
                    retired: w.retired,
                    issued_ms: w.issued_ms,
                    edge_pq: None,
                })
            }
            Self::VERSION_V2 => {
                let w: RetireWireV2 = decode_exact(&signed.body).ok_or(RetireError::Decode)?;
                let edge_pq =
                    pqsig::VerifyingKey::from_bytes(&w.edge_pq).map_err(|_| RetireError::Decode)?;
                if signed.sig.is_some() || signed.sigs.is_empty() {
                    return Err(RetireError::BadSignature);
                }
                if w.edge != *connected
                    || !verify_v2_sigs(
                        RETIRE_TAG_V2,
                        &signed.body,
                        &signed.sigs,
                        connected,
                        Some(&edge_pq),
                    )
                {
                    return Err(RetireError::BadSignature);
                }
                Ok(Retire {
                    v: w.v,
                    edge: w.edge,
                    retired: w.retired,
                    issued_ms: w.issued_ms,
                    edge_pq: Some(edge_pq),
                })
            }
            _ => Err(RetireError::Decode),
        }
    }
}

impl Rekey {
    /// A version-1 rekey of `old` to `new` at one edge; `revoke` becomes the mesh's whole revoke list there.
    pub fn new(
        domain: impl Into<String>,
        edge: PublicKey,
        old: PublicKey,
        new: PublicKey,
        revoke: Vec<PublicKey>,
        issued_ms: u64,
    ) -> Self {
        Rekey {
            v: Self::VERSION,
            domain: domain.into(),
            edge,
            old,
            new,
            revoke,
            issued_ms,
            old_pq: None,
            new_pq: None,
        }
    }

    /// A version-2 hybrid rekey of `(old, old_pq)` to `(new, new_pq)` at one edge (design 241 §3.2).
    #[allow(clippy::too_many_arguments)]
    pub fn new_v2(
        domain: impl Into<String>,
        edge: PublicKey,
        old: PublicKey,
        old_pq: Option<pqsig::VerifyingKey>,
        new: PublicKey,
        new_pq: pqsig::VerifyingKey,
        revoke: Vec<PublicKey>,
        issued_ms: u64,
    ) -> Self {
        Rekey {
            v: Self::VERSION_V2,
            domain: domain.into(),
            edge,
            old,
            new,
            revoke,
            issued_ms,
            old_pq,
            new_pq: Some(new_pq),
        }
    }

    /// The chained rekey of the heal rule (§5.7): the edge holds `to`, this engine's stash holds `to`'s secret, so
    /// it moves the mesh on from `to` to the settled key, keeping `revoke` and `issued_ms`.
    pub fn chain(&self, to: PublicKey) -> Rekey {
        Rekey {
            old: to,
            ..self.clone()
        }
    }

    /// Like [`Self::chain`], also updating `old_pq` for a v2 hybrid chained rekey.
    pub fn chain_v2(&self, to: PublicKey, to_pq: Option<pqsig::VerifyingKey>) -> Rekey {
        Rekey {
            old: to,
            old_pq: to_pq,
            ..self.clone()
        }
    }
}

/// What a holder in `sending` does with `409 mesh_rekeyed {to}` (§5.7 state table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RekeyConflict {
    /// `to` is the settled key: another holder already sent it. Go to `confirming`.
    Confirming,
    /// `to` is a key in this engine's stash: send [`Rekey::chain`] signed from the stash, then `confirming`.
    Chain {
        /// The edge's current mesh id, whose secret is in the stash.
        from: PublicKey,
    },
    /// Any other key: wait `rekey_heal_secs`, then operator.
    Contested,
}

/// Classifies a `409 mesh_rekeyed {to}` answer to a rekey.
pub fn rekey_conflict(to: &PublicKey, settled: &PublicKey, stash: &[PublicKey]) -> RekeyConflict {
    if to == settled {
        RekeyConflict::Confirming
    } else if stash.contains(to) {
        RekeyConflict::Chain { from: *to }
    } else {
        RekeyConflict::Contested
    }
}

/// The two endpoint keys a shipped default edge pins (§5.5, D15), plus the keys a [`Retire`] took out of use.
/// Clients dial `live`, and `standby` after `live` has been unreachable for
/// [`crate::limits::STANDBY_AFTER_MS`]; a valid retire notice from `standby` promotes it for good.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgePins {
    /// The key dialed first.
    pub live: PublicKey,
    /// The cold standby, if pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<PublicKey>,
    /// Keys never dialed again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired: Vec<PublicKey>,
    /// Optional SHA-256 of the pinned standby edge's ML-DSA-65 verifying key (design 241 §3.2).
    /// When set, `accept_retire` rejects v1 downgrades and mismatched PQ keys.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "b64::opt_array"
    )]
    pub standby_pq_hash: Option<[u8; 32]>,
}

impl EdgePins {
    /// Pins `live` and an optional `standby`.
    pub fn new(live: PublicKey, standby: Option<PublicKey>) -> Self {
        EdgePins {
            live,
            standby,
            retired: Vec::new(),
            standby_pq_hash: None,
        }
    }

    /// Pin the standby edge's ML-DSA-65 public key SHA-256 fingerprint.
    pub fn with_standby_pq_hash(mut self, hash: [u8; 32]) -> Self {
        self.standby_pq_hash = Some(hash);
        self
    }

    /// Keys to try, in order: `live`, then `standby`; never a retired key.
    pub fn dial_order(&self) -> Vec<PublicKey> {
        std::iter::once(self.live)
            .chain(self.standby)
            .filter(|k| !self.retired.contains(k))
            .collect()
    }

    /// Applies `welcome.retire` from the `connected` edge: it must verify ([`Retire::verify`]), be signed by the
    /// pinned standby and retire the pinned live key. When `standby_pq_hash` is pinned, the notice must be v2 and
    /// carry the matching ML-DSA-65 key. Then `standby` becomes `live` and the old key is retired.
    /// A notice already applied (`retired` already retired, signer already live) is accepted again unchanged.
    pub fn accept_retire(
        &mut self,
        signed: &Signed,
        connected: &PublicKey,
    ) -> Result<Retire, RetireError> {
        let r = Retire::verify(signed, connected)?;
        if self.live == r.edge && self.retired.contains(&r.retired) {
            return Ok(r);
        }
        if self.standby != Some(r.edge) || self.live != r.retired {
            return Err(RetireError::NotPinned);
        }
        if let Some(expected_hash) = self.standby_pq_hash {
            match r.edge_pq.as_ref() {
                Some(vk) if vk.sha256() == expected_hash => {}
                Some(_) => return Err(RetireError::NotPinned),
                None => return Err(RetireError::BadSignature),
            }
        }
        self.retired.push(r.retired);
        self.live = r.edge;
        self.standby = None;
        self.standby_pq_hash = None;
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 3_600_000;
    const T0: u64 = 1_800_000_000_000;

    fn key(b: u8) -> SecretKey {
        SecretKey::from_bytes(&[b; 32])
    }

    fn pq_key(b: u8) -> pqsig::SigningKey {
        pqsig::SigningKey::from_seed(&[b; pqsig::SEED_LEN])
    }

    fn setup() -> (SecretKey, SecretKey, EdgeIdentity, Signed) {
        let mesh = key(1);
        let engine = key(2);
        let edge = EdgeIdentity {
            edge: key(3).public(),
            domain: "tun.zip".into(),
        };
        let d = Delegation::new("tun.zip", edge.edge, mesh.public(), engine.public(), T0, T0);
        let s = d.sign(&mesh).unwrap();
        (mesh, engine, edge, s)
    }

    #[test]
    fn delegation_good_and_wire_round_trip() {
        let (mesh, engine, edge, s) = setup();
        let json = serde_json::to_string(&s).unwrap();
        // v1 JSON must contain ONLY `body` and `sig` — wire-identical to pre-PQ builds.
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let obj = v.as_object().unwrap();
        assert_eq!(obj.len(), 2, "unexpected fields in v1 Signed JSON: {json}");
        assert!(obj.contains_key("body"));
        assert!(obj.contains_key("sig"));
        assert!(!obj.contains_key("sigs"));

        let back: Signed = serde_json::from_str(&json).unwrap();
        let d = Delegation::verify(&back, &engine.public(), &edge, T0 + H, 25 * H).unwrap();
        assert_eq!(d.mesh, mesh.public());
        assert_eq!(d.mesh_pq, None);
        assert_eq!(d.expires_ms, T0 + 24 * H);
    }

    /// Pin exact v1 JSON wire compatibility against a fixture of the pre-PQ wire format
    /// (`{"body":"...","sig":"..."}` and `{"body":"...","sig_old":"...","sig_new":"..."}`).
    #[test]
    fn v1_json_fixture_is_wire_identical() {
        let (mesh, engine, edge, s) = setup();
        // Construct pre-PQ postcard + JSON directly without going through the v2 types.
        let raw_body = encode(&DelegationWireV1 {
            v: 1,
            domain: "tun.zip".into(),
            edge: edge.edge,
            mesh: mesh.public(),
            engine: engine.public(),
            issued_ms: T0,
            expires_ms: T0 + DELEGATION_TTL_MS,
        });
        let raw_sig = sign_raw(DELEGATION_TAG, &raw_body, &mesh);
        let legacy_json = format!(
            r#"{{"body":"{}","sig":"{}"}}"#,
            b64::encode(&raw_body),
            b64::encode(&raw_sig),
        );
        assert_eq!(serde_json::to_string(&s).unwrap(), legacy_json);
        let parsed: Signed = serde_json::from_str(&legacy_json).unwrap();
        assert_eq!(parsed, s);
        let d = Delegation::verify(&parsed, &engine.public(), &edge, T0, 25 * H).unwrap();
        assert_eq!(d.v, 1);

        // Same wire-identity check for v1 SignedRekey.
        let (old, new) = (key(1), key(4));
        let r = Rekey::new(
            "tun.zip",
            edge.edge,
            old.public(),
            new.public(),
            vec![key(5).public()],
            T0,
        );
        let sr = r.sign(&old, &new).unwrap();
        let raw_rk_body = encode(&RekeyWireV1 {
            v: 1,
            domain: "tun.zip".into(),
            edge: edge.edge,
            old: old.public(),
            new: new.public(),
            revoke: vec![key(5).public()],
            issued_ms: T0,
        });
        let legacy_rk_json = format!(
            r#"{{"body":"{}","sig_old":"{}","sig_new":"{}"}}"#,
            b64::encode(&raw_rk_body),
            b64::encode(&sign_raw(REKEY_TAG, &raw_rk_body, &old)),
            b64::encode(&sign_raw(REKEY_TAG, &raw_rk_body, &new)),
        );
        assert_eq!(serde_json::to_string(&sr).unwrap(), legacy_rk_json);
        let parsed_rk: SignedRekey = serde_json::from_str(&legacy_rk_json).unwrap();
        assert_eq!(parsed_rk, sr);
        assert_eq!(Rekey::verify(&parsed_rk, &edge).unwrap(), r);
    }

    #[test]
    fn delegation_tampered() {
        let (_, engine, edge, mut s) = setup();
        let last = s.body.len() - 1;
        s.body[last] ^= 1;
        let e = Delegation::verify(&s, &engine.public(), &edge, T0, 25 * H).unwrap_err();
        assert!(
            matches!(e, DelegationError::BadSignature | DelegationError::Decode),
            "{e:?}"
        );
        let (_, engine, edge, mut s) = setup();
        s.sig.as_mut().unwrap()[0] ^= 1;
        assert_eq!(
            Delegation::verify(&s, &engine.public(), &edge, T0, 25 * H),
            Err(DelegationError::BadSignature)
        );
    }

    #[test]
    fn delegation_signed_by_another_key_is_refused() {
        let (_, engine, edge, _) = setup();
        let d = Delegation::new(
            "tun.zip",
            edge.edge,
            key(1).public(),
            engine.public(),
            T0,
            T0,
        );
        assert_eq!(d.sign(&key(9)), Err(DelegationError::KeyMismatch));
        let body = encode(&DelegationWireV1 {
            v: d.v,
            domain: d.domain,
            edge: d.edge,
            mesh: d.mesh,
            engine: d.engine,
            issued_ms: d.issued_ms,
            expires_ms: d.expires_ms,
        });
        let forged = Signed {
            sig: Some(sign_raw(DELEGATION_TAG, &body, &key(9))),
            sigs: Vec::new(),
            body,
        };
        assert_eq!(
            Delegation::verify(&forged, &engine.public(), &edge, T0, 25 * H),
            Err(DelegationError::BadSignature)
        );
    }

    #[test]
    fn delegation_v2_hybrid_verify_tamper_and_cross_tag() {
        let mesh = key(1);
        let mesh_pq = pq_key(11);
        let engine = key(2);
        let edge = EdgeIdentity {
            edge: key(3).public(),
            domain: "tun.zip".into(),
        };
        let d = Delegation::new_v2(
            "tun.zip",
            edge.edge,
            mesh.public(),
            mesh_pq.verifying_key(),
            engine.public(),
            T0,
            T0,
        );
        let s = d.sign_v2(&mesh, &mesh_pq).unwrap();
        assert!(s.is_v2());
        assert!(s.sig.is_none());
        assert_eq!(s.sigs.len(), 2);

        // JSON round-trip and size check inside Hello < MAX_JSON_BODY.
        let hello = crate::Hello {
            v: crate::PROTOCOL_MAJOR,
            delegation: s.clone(),
            invite: None,
            client: crate::version::client_agent("2.25.5"),
            terms_rev: Some("2026-01".into()),
        };
        let hello_json = serde_json::to_vec(&hello).unwrap();
        assert!(
            hello_json.len() < crate::limits::MAX_JSON_BODY,
            "v2 Hello JSON {} >= MAX_JSON_BODY {}",
            hello_json.len(),
            crate::limits::MAX_JSON_BODY
        );
        let back_hello: crate::Hello = serde_json::from_slice(&hello_json).unwrap();
        let verified = Delegation::verify(
            &back_hello.delegation,
            &engine.public(),
            &edge,
            T0 + H,
            25 * H,
        )
        .unwrap();
        assert_eq!(verified.v, 2);
        assert_eq!(verified.mesh, mesh.public());
        assert_eq!(verified.mesh_pq, Some(mesh_pq.verifying_key()));

        // Tamper Ed25519 signature -> fails.
        let mut bad_ed = s.clone();
        bad_ed.sigs[0].sig[0] ^= 1;
        assert_eq!(
            Delegation::verify(&bad_ed, &engine.public(), &edge, T0, 25 * H),
            Err(DelegationError::BadSignature)
        );

        // Tamper ML-DSA-65 signature -> fails.
        let mut bad_pq = s.clone();
        bad_pq.sigs[1].sig[0] ^= 1;
        assert_eq!(
            Delegation::verify(&bad_pq, &engine.public(), &edge, T0, 25 * H),
            Err(DelegationError::BadSignature)
        );

        // Strip ML-DSA-65 signature (Ed25519-only on v2 body) -> fails.
        let mut stripped = s.clone();
        stripped.sigs.retain(|x| x.alg == pqsig::SigAlg::Ed25519);
        assert_eq!(
            Delegation::verify(&stripped, &engine.public(), &edge, T0, 25 * H),
            Err(DelegationError::BadSignature)
        );

        // Duplicate algorithm -> fails.
        let mut dup = s.clone();
        dup.sigs.push(s.sigs[0].clone());
        assert_eq!(
            Delegation::verify(&dup, &engine.public(), &edge, T0, 25 * H),
            Err(DelegationError::BadSignature)
        );

        // Cross-tag: v2 body signed with v1 DELEGATION_TAG or REKEY_TAG_V2 -> fails.
        let cross_v1_tag = Signed {
            body: s.body.clone(),
            sig: None,
            sigs: sign_v2_sigs(DELEGATION_TAG, &s.body, &mesh, Some(&mesh_pq)),
        };
        assert_eq!(
            Delegation::verify(&cross_v1_tag, &engine.public(), &edge, T0, 25 * H),
            Err(DelegationError::BadSignature)
        );
        let cross_rekey_tag = Signed {
            body: s.body.clone(),
            sig: None,
            sigs: sign_v2_sigs(REKEY_TAG_V2, &s.body, &mesh, Some(&mesh_pq)),
        };
        assert_eq!(
            Delegation::verify(&cross_rekey_tag, &engine.public(), &edge, T0, 25 * H),
            Err(DelegationError::BadSignature)
        );

        // Mixing v1 `sig` onto a v2 envelope -> fails.
        let mut mixed = s.clone();
        mixed.sig = Some(sign_raw(DELEGATION_TAG, &s.body, &mesh));
        assert_eq!(
            Delegation::verify(&mixed, &engine.public(), &edge, T0, 25 * H),
            Err(DelegationError::BadSignature)
        );
    }

    #[test]
    fn delegation_expired_and_skew() {
        let (_, engine, edge, s) = setup();
        let p = engine.public();
        let e = Delegation::verify(&s, &p, &edge, T0 + 24 * H, 25 * H).unwrap_err();
        assert_eq!(
            e,
            DelegationError::Expired {
                now_ms: T0 + 24 * H
            }
        );
        assert_eq!(e.code(), ErrorCode::DelegationExpired);
        // 5 min early is fine, one ms more is not.
        assert!(Delegation::verify(&s, &p, &edge, T0 - 5 * 60_000, 25 * H).is_ok());
        let e = Delegation::verify(&s, &p, &edge, T0 - 5 * 60_000 - 1, 25 * H).unwrap_err();
        assert_eq!(e.code(), ErrorCode::DelegationNotYetValid);
        assert_eq!(e.now_ms(), Some(T0 - 5 * 60_000 - 1));
    }

    #[test]
    fn delegation_issued_at_min_of_clocks() {
        let d = Delegation::new(
            "tun.zip",
            key(3).public(),
            key(1).public(),
            key(2).public(),
            T0 + H,
            T0,
        );
        assert_eq!(d.issued_ms, T0);
        assert!(Delegation::clock_off(T0 + H, T0));
        assert!(!Delegation::clock_off(T0 + 60_000, T0));
        assert_eq!(Delegation::clock_skew_ms(T0, T0 + 1000), -1000);
    }

    #[test]
    fn delegation_wrong_engine_edge_domain_ttl() {
        let (mesh, engine, edge, s) = setup();
        let e = Delegation::verify(&s, &key(7).public(), &edge, T0, 25 * H).unwrap_err();
        assert_eq!(e, DelegationError::EngineNotPeer);
        assert_eq!(e.code(), ErrorCode::BadDelegation);
        let other = EdgeIdentity {
            edge: key(8).public(),
            domain: "tun.zip".into(),
        };
        assert_eq!(
            Delegation::verify(&s, &engine.public(), &other, T0, 25 * H),
            Err(DelegationError::WrongEdge)
        );
        let other = EdgeIdentity {
            edge: edge.edge,
            domain: "example.org".into(),
        };
        assert_eq!(
            Delegation::verify(&s, &engine.public(), &other, T0, 25 * H),
            Err(DelegationError::WrongDomain)
        );
        let mut long = Delegation::open(&s).unwrap();
        long.expires_ms = long.issued_ms + 26 * H;
        let s = long.sign(&mesh).unwrap();
        assert_eq!(
            Delegation::verify(&s, &engine.public(), &edge, T0, 25 * H),
            Err(DelegationError::Lifetime)
        );
    }

    #[test]
    fn rekey_sign_verify() {
        let edge = EdgeIdentity {
            edge: key(3).public(),
            domain: "tun.zip".into(),
        };
        let (old, new) = (key(1), key(4));
        let r = Rekey::new(
            "tun.zip",
            edge.edge,
            old.public(),
            new.public(),
            vec![key(5).public()],
            T0,
        );
        let s = r.sign(&old, &new).unwrap();
        let json = serde_json::to_string(&s).unwrap();
        let back: SignedRekey = serde_json::from_str(&json).unwrap();
        assert_eq!(Rekey::verify(&back, &edge).unwrap(), r);

        let mut bad = s.clone();
        bad.sig_new.as_mut().unwrap()[3] ^= 1;
        let e = Rekey::verify(&bad, &edge).unwrap_err();
        assert_eq!(e, RekeyError::BadNewSignature);
        assert_eq!(e.code(), ErrorCode::BadSignature);
        let mut bad = s.clone();
        bad.sig_old = bad.sig_new;
        assert_eq!(Rekey::verify(&bad, &edge), Err(RekeyError::BadOldSignature));
        assert_eq!(r.sign(&new, &old), Err(RekeyError::KeyMismatch));
        let other = EdgeIdentity {
            edge: key(8).public(),
            domain: "tun.zip".into(),
        };
        assert_eq!(Rekey::verify(&s, &other), Err(RekeyError::WrongEdge));
        // Tags separate record kinds: a rekey body signed as a delegation never verifies.
        let cross = SignedRekey {
            sig_old: Some(sign_raw(DELEGATION_TAG, &s.body, &old)),
            sig_new: Some(sign_raw(DELEGATION_TAG, &s.body, &new)),
            sigs_old: Vec::new(),
            sigs_new: Vec::new(),
            body: s.body.clone(),
        };
        assert_eq!(
            Rekey::verify(&cross, &edge),
            Err(RekeyError::BadOldSignature)
        );
    }

    #[test]
    fn rekey_v2_hybrid_verify_tamper_cross_tag_and_size() {
        let edge = EdgeIdentity {
            edge: key(3).public(),
            domain: "tun.zip".into(),
        };
        let (old, new) = (key(1), key(4));
        let (old_pq, new_pq) = (pq_key(21), pq_key(24));
        let r = Rekey::new_v2(
            "tun.zip",
            edge.edge,
            old.public(),
            Some(old_pq.verifying_key()),
            new.public(),
            new_pq.verifying_key(),
            vec![key(5).public(), key(6).public()],
            T0,
        );
        let s = r.sign_v2(&old, Some(&old_pq), &new, &new_pq).unwrap();
        assert!(s.is_v2());
        let json = serde_json::to_vec(&s).unwrap();
        assert!(
            json.len() < crate::limits::MAX_JSON_BODY,
            "v2 SignedRekey JSON {} >= MAX_JSON_BODY {}",
            json.len(),
            crate::limits::MAX_JSON_BODY
        );
        let back: SignedRekey = serde_json::from_slice(&json).unwrap();
        assert_eq!(Rekey::verify(&back, &edge).unwrap(), r);

        // Tamper old Ed25519 sig -> BadOldSignature.
        let mut bad = s.clone();
        bad.sigs_old[0].sig[0] ^= 1;
        assert_eq!(Rekey::verify(&bad, &edge), Err(RekeyError::BadOldSignature));

        // Tamper old ML-DSA-65 sig -> BadOldSignature.
        let mut bad = s.clone();
        bad.sigs_old[1].sig[0] ^= 1;
        assert_eq!(Rekey::verify(&bad, &edge), Err(RekeyError::BadOldSignature));

        // Tamper new Ed25519 sig -> BadNewSignature.
        let mut bad = s.clone();
        bad.sigs_new[0].sig[0] ^= 1;
        assert_eq!(Rekey::verify(&bad, &edge), Err(RekeyError::BadNewSignature));

        // Tamper new ML-DSA-65 sig -> BadNewSignature.
        let mut bad = s.clone();
        bad.sigs_new[1].sig[0] ^= 1;
        assert_eq!(Rekey::verify(&bad, &edge), Err(RekeyError::BadNewSignature));

        // Cross-tag: v2 rekey signed under DELEGATION_TAG_V2 -> fails.
        let cross = SignedRekey {
            body: s.body.clone(),
            sig_old: None,
            sig_new: None,
            sigs_old: sign_v2_sigs(DELEGATION_TAG_V2, &s.body, &old, Some(&old_pq)),
            sigs_new: sign_v2_sigs(DELEGATION_TAG_V2, &s.body, &new, Some(&new_pq)),
        };
        assert_eq!(
            Rekey::verify(&cross, &edge),
            Err(RekeyError::BadOldSignature)
        );

        // Upgrade rekey: pre-PQ `old` (old_pq = None) moving to PQ `new`.
        let r_up = Rekey::new_v2(
            "tun.zip",
            edge.edge,
            old.public(),
            None,
            new.public(),
            new_pq.verifying_key(),
            vec![],
            T0,
        );
        let s_up = r_up.sign_v2(&old, None, &new, &new_pq).unwrap();
        assert_eq!(s_up.sigs_old.len(), 1);
        assert_eq!(s_up.sigs_new.len(), 2);
        assert_eq!(Rekey::verify(&s_up, &edge).unwrap(), r_up);
    }

    #[test]
    fn retire_only_from_connected_edge() {
        let standby = key(6);
        let r = Retire::new(standby.public(), key(3).public(), T0);
        let s = r.sign(&standby).unwrap();
        assert_eq!(Retire::verify(&s, &standby.public()).unwrap(), r);
        assert_eq!(
            Retire::verify(&s, &key(3).public()),
            Err(RetireError::BadSignature)
        );
    }

    #[test]
    fn retire_v2_hybrid_and_pin_anti_downgrade() {
        let (live, standby) = (key(3), key(6));
        let standby_pq = pq_key(66);
        let other_pq = pq_key(77);

        let r2 = Retire::new_v2(
            standby.public(),
            standby_pq.verifying_key(),
            live.public(),
            T0,
        );
        let s2 = r2.sign_v2(&standby, &standby_pq).unwrap();
        assert!(s2.is_v2());
        assert_eq!(Retire::verify(&s2, &standby.public()).unwrap(), r2);

        // Tamper either sig fails.
        let mut bad_ed = s2.clone();
        bad_ed.sigs[0].sig[0] ^= 1;
        assert_eq!(
            Retire::verify(&bad_ed, &standby.public()),
            Err(RetireError::BadSignature)
        );
        let mut bad_pq = s2.clone();
        bad_pq.sigs[1].sig[0] ^= 1;
        assert_eq!(
            Retire::verify(&bad_pq, &standby.public()),
            Err(RetireError::BadSignature)
        );

        // Cross-tag fails.
        let cross = Signed {
            body: s2.body.clone(),
            sig: None,
            sigs: sign_v2_sigs(DELEGATION_TAG_V2, &s2.body, &standby, Some(&standby_pq)),
        };
        assert_eq!(
            Retire::verify(&cross, &standby.public()),
            Err(RetireError::BadSignature)
        );

        // EdgePins with standby_pq_hash rejects v1 downgrade and wrong PQ key.
        let mut pins = EdgePins::new(live.public(), Some(standby.public()))
            .with_standby_pq_hash(standby_pq.verifying_key().sha256());
        let s1 = Retire::new(standby.public(), live.public(), T0)
            .sign(&standby)
            .unwrap();
        assert_eq!(
            pins.accept_retire(&s1, &standby.public()),
            Err(RetireError::BadSignature)
        );
        let wrong_pq = Retire::new_v2(
            standby.public(),
            other_pq.verifying_key(),
            live.public(),
            T0,
        )
        .sign_v2(&standby, &other_pq)
        .unwrap();
        assert_eq!(
            pins.accept_retire(&wrong_pq, &standby.public()),
            Err(RetireError::NotPinned)
        );
        pins.accept_retire(&s2, &standby.public()).unwrap();
        assert_eq!(pins.live, standby.public());
        assert_eq!(pins.standby, None);
        assert_eq!(pins.standby_pq_hash, None);
    }

    #[test]
    fn rekey_chain_heal_and_conflict_rule() {
        let edge = EdgeIdentity {
            edge: key(3).public(),
            domain: "tun.zip".into(),
        };
        // K → S was beaten by K → T (T's secret is in our stash): chain T → S.
        let (k, s, t) = (key(1), key(4), key(9));
        let first = Rekey::new(
            "tun.zip",
            edge.edge,
            k.public(),
            s.public(),
            vec![key(5).public()],
            T0,
        );
        assert_eq!(
            rekey_conflict(&t.public(), &s.public(), &[k.public(), t.public()]),
            RekeyConflict::Chain { from: t.public() }
        );
        assert_eq!(
            rekey_conflict(&s.public(), &s.public(), &[]),
            RekeyConflict::Confirming
        );
        assert_eq!(
            rekey_conflict(&key(11).public(), &s.public(), &[k.public()]),
            RekeyConflict::Contested
        );
        let chained = first.chain(t.public());
        assert_eq!((chained.old, chained.new), (t.public(), s.public()));
        assert_eq!(chained.revoke, first.revoke);
        let signed = chained.sign(&t, &s).unwrap();
        assert_eq!(Rekey::verify(&signed, &edge).unwrap(), chained);
        // The first rekey's signatures do not carry over to the chained body.
        let s1 = first.sign(&k, &s).unwrap();
        let forged = SignedRekey {
            body: signed.body.clone(),
            ..s1
        };
        assert_eq!(
            Rekey::verify(&forged, &edge),
            Err(RekeyError::BadOldSignature)
        );
        // Tampered body.
        let mut bad = signed.clone();
        let last = bad.body.len() - 1;
        bad.body[last] ^= 1;
        assert!(Rekey::verify(&bad, &edge).is_err());
    }

    #[test]
    fn edge_pins_accept_only_the_standby_retiring_live() {
        let (live, standby, stranger) = (key(3), key(6), key(12));
        let notice = |signer: &SecretKey, retired: PublicKey| {
            Retire::new(signer.public(), retired, T0)
                .sign(signer)
                .unwrap()
        };
        let mut pins = EdgePins::new(live.public(), Some(standby.public()));
        assert_eq!(pins.dial_order(), vec![live.public(), standby.public()]);

        // A stranger edge retiring live: verifies (it is the connected edge) but is not pinned.
        let s = notice(&stranger, live.public());
        assert_eq!(
            pins.accept_retire(&s, &stranger.public()),
            Err(RetireError::NotPinned)
        );
        // The standby retiring some other key.
        let s = notice(&standby, stranger.public());
        assert_eq!(
            pins.accept_retire(&s, &standby.public()),
            Err(RetireError::NotPinned)
        );
        // Tampered signature.
        let mut s = notice(&standby, live.public());
        s.sig.as_mut().unwrap()[0] ^= 1;
        assert_eq!(
            pins.accept_retire(&s, &standby.public()),
            Err(RetireError::BadSignature)
        );
        assert_eq!(pins, EdgePins::new(live.public(), Some(standby.public())));

        let s = notice(&standby, live.public());
        pins.accept_retire(&s, &standby.public()).unwrap();
        assert_eq!(pins.live, standby.public());
        assert_eq!(pins.standby, None);
        assert_eq!(pins.dial_order(), vec![standby.public()]);
        // Re-delivered in every later welcome: idempotent.
        pins.accept_retire(&s, &standby.public()).unwrap();
        assert_eq!(pins.retired, vec![live.public()]);

        let j = serde_json::to_string(&pins).unwrap();
        assert_eq!(serde_json::from_str::<EdgePins>(&j).unwrap(), pins);
        let old: EdgePins =
            serde_json::from_str(&format!(r#"{{"live":"{}"}}"#, live.public())).unwrap();
        assert_eq!(old, EdgePins::new(live.public(), None));
    }
}
