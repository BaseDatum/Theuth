//! Harness X25519 + ML-KEM-768 + ML-DSA-65 identity (`<data_dir>/link/identity`,
//! `<data_dir>/link/identity.mlkem`, and `<data_dir>/link/identity.mldsa`, 31 §4.1, 241 §3.5,
//! 241 link-3 §3) and the Noise / HKDF / ML-DSA constants every handshake shares.

use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit as _, Mac as _};
use ml_kem::kem::{Decapsulate as _, Encapsulate as _, KeyExport as _};
use ml_kem::{B32, DecapsulationKey768, EncapsulationKey768, MlKem768};
use sha2::{Digest as _, Sha256};
use snow::params::DHChoice;
use snow::resolvers::{CryptoResolver, DefaultResolver};
use zeroize::Zeroizing;

/// Noise suite of every pattern (contract §Noise).
pub const SUITE: &str = "25519_AESGCM_SHA256";
/// Link-1 subprotocol / prologue prefix.
pub const PROTOCOL: &str = "theuth-link-1";
/// Link-2 post-quantum hybrid subprotocol / prologue prefix (241 §4.1).
pub const PROTOCOL_V2: &str = "theuth-link-2";
/// Link-3 post-quantum hybrid confidentiality + ML-DSA-65 auth subprotocol / prologue prefix (241 link-3 §3).
pub const PROTOCOL_V3: &str = "theuth-link-3";
/// WebSocket `Sec-WebSocket-Protocol` offer order for v3-capable clients/uplinks (241 link-3 §3).
pub const SUBPROTOCOLS: &str = "theuth-link-3, theuth-link-2, theuth-link-1";

/// FIPS 203 ML-KEM-768 seed length (`d ‖ z`, bytes).
pub const MLKEM768_SEED_LEN: usize = 64;
/// FIPS 203 ML-KEM-768 encapsulation (public) key length (bytes).
pub const MLKEM768_PK_LEN: usize = 1184;
/// FIPS 203 ML-KEM-768 ciphertext length (bytes).
pub const MLKEM768_CT_LEN: usize = 1088;
/// FIPS 203 ML-KEM-768 shared secret length (bytes).
pub const MLKEM768_SS_LEN: usize = 32;

/// FIPS 204 ML-DSA-65 seed length (bytes).
pub const MLDSA65_SEED_LEN: usize = pqsig::SEED_LEN;
/// FIPS 204 ML-DSA-65 verifying (public) key length (bytes).
pub const MLDSA65_PK_LEN: usize = pqsig::PK_LEN;
/// FIPS 204 ML-DSA-65 signature length (bytes).
pub const MLDSA65_SIG_LEN: usize = pqsig::SIG_LEN;

/// RFC 5869 HKDF-SHA256 salt for `theuth-link-2` (241 §4.1).
pub const HKDF_SALT_V2: &[u8] = b"theuth-link-2";
/// RFC 5869 HKDF-SHA256 salt for `theuth-link-3` (241 link-3 §3).
pub const HKDF_SALT_V3: &[u8] = b"theuth-link-3";
/// HKDF `info` for `theuth-link-2` / `theuth-link-3` pairing handshakes (`IKpsk2`).
pub const HKDF_INFO_PAIR: &[u8] = b"pair";
/// HKDF `info` for `theuth-link-2` / `theuth-link-3` session handshakes (`IKpsk2`).
pub const HKDF_INFO_SESSION: &[u8] = b"session";
/// HKDF `info` for `theuth-link-2` / `theuth-link-3` relay uplink handshakes (`NKpsk2`).
pub const HKDF_INFO_UPLINK: &[u8] = b"uplink";

/// ML-DSA-65 domain-separation tag for responder (`EngineAuth`) channel-binding signatures (26 B).
pub const ENGINE_AUTH_TAG_V3: &[u8] = b"theuth-link-3/engine-auth\0";
/// ML-DSA-65 domain-separation tag for initiator (`DeviceAuth`) channel-binding signatures (26 B).
pub const DEVICE_AUTH_TAG_V3: &[u8] = b"theuth-link-3/device-auth\0";
/// Version byte of `EngineAuth` / `DeviceAuth` raw Noise Transport Record #0 frames.
pub const AUTH_VERSION_V3: u8 = 0x03;
/// Flag bit 0 (`PK_PRESENT`) of `EngineAuth` / `DeviceAuth` frames; bits 1..7 MUST be 0.
pub const AUTH_FLAG_PK: u8 = 0x01;

/// Independent ML-KEM-768 static keypair derived from a 64-byte FIPS 203 seed (`d ‖ z`).
#[derive(Clone)]
pub struct MlKemIdentity {
    seed: Zeroizing<[u8; MLKEM768_SEED_LEN]>,
    dk: DecapsulationKey768,
    /// Serialized 1,184-byte ML-KEM-768 encapsulation (public) key.
    pub public: [u8; MLKEM768_PK_LEN],
}

impl MlKemIdentity {
    /// Derive an ML-KEM-768 keypair from its 64-byte FIPS 203 seed (`d ‖ z`).
    pub fn from_seed(seed: &[u8; MLKEM768_SEED_LEN]) -> Self {
        let mut owned = Zeroizing::new([0u8; MLKEM768_SEED_LEN]);
        owned.copy_from_slice(seed);
        let dk = DecapsulationKey768::from_seed((*owned).into());
        let ek_bytes = dk.encapsulation_key().to_bytes();
        let mut public = [0u8; MLKEM768_PK_LEN];
        public.copy_from_slice(ek_bytes.as_slice());
        Self {
            seed: owned,
            dk,
            public,
        }
    }

    /// Generate a fresh random ML-KEM-768 keypair.
    pub fn generate() -> Self {
        let mut seed = Zeroizing::new([0u8; MLKEM768_SEED_LEN]);
        rand::fill(&mut *seed);
        Self::from_seed(&seed)
    }

    /// The 64-byte FIPS 203 seed (`d ‖ z`).
    pub fn seed(&self) -> &[u8; MLKEM768_SEED_LEN] {
        &self.seed
    }

    /// `base64url_nopad(public)` (1,579 ASCII chars).
    pub fn public_b64(&self) -> String {
        b64(&self.public)
    }

    /// Decapsulate a 1,088-byte ciphertext into a 32-byte shared secret (implicit rejection).
    pub fn decapsulate(&self, ct: &[u8; MLKEM768_CT_LEN]) -> Zeroizing<[u8; MLKEM768_SS_LEN]> {
        let ct_arr: ml_kem::Ciphertext<MlKem768> = (*ct).into();
        let ss = self.dk.decapsulate(&ct_arr);
        let mut out = Zeroizing::new([0u8; MLKEM768_SS_LEN]);
        out.copy_from_slice(ss.as_slice());
        out
    }
}

/// Independent ML-DSA-65 static signing keypair derived from a 32-byte FIPS 204 seed.
#[derive(Clone)]
pub struct MlDsaIdentity {
    seed: Zeroizing<[u8; MLDSA65_SEED_LEN]>,
    sk: pqsig::SigningKey,
    /// Decoded FIPS 204 verifying key.
    pub verifying_key: pqsig::VerifyingKey,
    /// Serialized 1,952-byte ML-DSA-65 verifying (public) key.
    pub public: [u8; MLDSA65_PK_LEN],
    /// Cached `SHA-256(public)` (32 bytes).
    public_hash: [u8; 32],
}

impl MlDsaIdentity {
    /// Derive an ML-DSA-65 keypair from its 32-byte FIPS 204 seed.
    pub fn from_seed(seed: &[u8; MLDSA65_SEED_LEN]) -> Self {
        let mut owned = Zeroizing::new([0u8; MLDSA65_SEED_LEN]);
        owned.copy_from_slice(seed);
        let sk = pqsig::SigningKey::from_seed(&owned);
        let verifying_key = sk.verifying_key();
        let public = verifying_key.to_bytes();
        let public_hash = verifying_key.sha256();
        Self {
            seed: owned,
            sk,
            verifying_key,
            public,
            public_hash,
        }
    }

    /// Generate a fresh random ML-DSA-65 keypair.
    pub fn generate() -> Self {
        let mut seed = Zeroizing::new([0u8; MLDSA65_SEED_LEN]);
        rand::fill(&mut *seed);
        Self::from_seed(&seed)
    }

    /// The 32-byte FIPS 204 seed.
    pub fn seed(&self) -> &[u8; MLDSA65_SEED_LEN] {
        &self.seed
    }

    /// `base64url_nopad(public)` (2,603 ASCII chars).
    pub fn public_b64(&self) -> String {
        b64(&self.public)
    }

    /// `SHA-256(public)` (32 bytes).
    pub fn public_hash(&self) -> [u8; 32] {
        self.public_hash
    }

    /// Sign `tag ‖ body` deterministically under FIPS 204 Algorithm 2 (`ctx = b""`).
    pub fn sign_tagged(&self, tag: &[u8], body: &[u8]) -> [u8; MLDSA65_SIG_LEN] {
        self.sk.sign_tagged(tag, body).to_bytes()
    }
}

/// The harness static keypair and its derived id (plus optional independent ML-KEM-768 and ML-DSA-65 keypairs).
#[derive(Clone)]
pub struct Identity {
    /// X25519 private scalar as snow stores it.
    pub private: [u8; 32],
    /// X25519 public key.
    pub public: [u8; 32],
    /// `base64url_nopad(public)`, 43 chars.
    pub id: String,
    /// Independent ML-KEM-768 static identity (`None` for link-1-only identities).
    pub mlkem: Option<MlKemIdentity>,
    /// Independent ML-DSA-65 static identity (`None` for link-1/link-2-only identities).
    pub mldsa: Option<MlDsaIdentity>,
}

impl Identity {
    /// Load `<dir>/identity` (32B X25519), `<dir>/identity.mlkem` (64B FIPS 203 seed), and
    /// `<dir>/identity.mldsa` (32B FIPS 204 seed), lazily creating missing files owner-only (`0600`).
    pub fn load_or_create(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join("identity");
        let private: [u8; 32] = match std::fs::read(&path) {
            Ok(bytes) => bytes
                .as_slice()
                .try_into()
                .map_err(|_| anyhow::anyhow!("{}: expected 32 bytes", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let kp = snow::Builder::new(params("NK")?).generate_keypair()?;
                let private: [u8; 32] = kp
                    .private
                    .as_slice()
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("snow keypair is not 32 bytes"))?;
                std::fs::create_dir_all(dir)?;
                match write_private(&path, &private) {
                    Ok(()) => private,
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        let bytes = std::fs::read(&path)?;
                        bytes
                            .as_slice()
                            .try_into()
                            .map_err(|_| anyhow::anyhow!("{}: expected 32 bytes", path.display()))?
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            Err(e) => return Err(e.into()),
        };

        let mlkem_path = dir.join("identity.mlkem");
        let mlkem_seed =
            load_or_create_seed::<MLKEM768_SEED_LEN>(dir, &mlkem_path, "identity.mlkem")?;
        let mldsa_path = dir.join("identity.mldsa");
        let mldsa_seed =
            load_or_create_seed::<MLDSA65_SEED_LEN>(dir, &mldsa_path, "identity.mldsa")?;

        Ok(Self::from_private_and_pq(private, &mlkem_seed, &mldsa_seed))
    }

    /// Derive public key and id from a private X25519 scalar (link-1-only: `mlkem = None`, `mldsa = None`).
    pub fn from_private(private: [u8; 32]) -> Self {
        let public = public_of(&private);
        Self {
            private,
            public,
            id: b64(&public),
            mlkem: None,
            mldsa: None,
        }
    }

    /// Derive an X25519 + ML-KEM-768 identity from both private seeds (link-2-only: `mldsa = None`).
    pub fn from_private_and_mlkem(private: [u8; 32], mlkem_seed: &[u8; MLKEM768_SEED_LEN]) -> Self {
        let public = public_of(&private);
        Self {
            private,
            public,
            id: b64(&public),
            mlkem: Some(MlKemIdentity::from_seed(mlkem_seed)),
            mldsa: None,
        }
    }

    /// Derive a full link-3 X25519 + ML-KEM-768 + ML-DSA-65 identity from all three seeds.
    pub fn from_private_and_pq(
        private: [u8; 32],
        mlkem_seed: &[u8; MLKEM768_SEED_LEN],
        mldsa_seed: &[u8; MLDSA65_SEED_LEN],
    ) -> Self {
        let public = public_of(&private);
        Self {
            private,
            public,
            id: b64(&public),
            mlkem: Some(MlKemIdentity::from_seed(mlkem_seed)),
            mldsa: Some(MlDsaIdentity::from_seed(mldsa_seed)),
        }
    }

    /// Derive an identity from a private X25519 scalar and an optional ML-KEM-768 seed.
    pub fn from_private_with_opt_mlkem(
        private: [u8; 32],
        mlkem_seed: Option<&[u8; MLKEM768_SEED_LEN]>,
    ) -> Self {
        Self::from_private_with_opt_pq(private, mlkem_seed, None)
    }

    /// Derive an identity from a private X25519 scalar and optional ML-KEM-768 / ML-DSA-65 seeds.
    pub fn from_private_with_opt_pq(
        private: [u8; 32],
        mlkem_seed: Option<&[u8; MLKEM768_SEED_LEN]>,
        mldsa_seed: Option<&[u8; MLDSA65_SEED_LEN]>,
    ) -> Self {
        let public = public_of(&private);
        Self {
            private,
            public,
            id: b64(&public),
            mlkem: mlkem_seed.map(MlKemIdentity::from_seed),
            mldsa: mldsa_seed.map(MlDsaIdentity::from_seed),
        }
    }

    /// The 1,184-byte ML-KEM-768 public key, if present.
    pub fn mlkem_public(&self) -> Option<&[u8; MLKEM768_PK_LEN]> {
        self.mlkem.as_ref().map(|m| &m.public)
    }

    /// The 64-byte ML-KEM-768 seed, if present.
    pub fn mlkem_seed(&self) -> Option<&[u8; MLKEM768_SEED_LEN]> {
        self.mlkem.as_ref().map(MlKemIdentity::seed)
    }

    /// The 1,952-byte ML-DSA-65 public key, if present.
    pub fn mldsa_public(&self) -> Option<&[u8; MLDSA65_PK_LEN]> {
        self.mldsa.as_ref().map(|m| &m.public)
    }

    /// The 32-byte ML-DSA-65 seed, if present.
    pub fn mldsa_seed(&self) -> Option<&[u8; MLDSA65_SEED_LEN]> {
        self.mldsa.as_ref().map(MlDsaIdentity::seed)
    }

    /// `SHA-256(mldsa_public)`, if present.
    pub fn mldsa_hash(&self) -> Option<[u8; 32]> {
        self.mldsa.as_ref().map(MlDsaIdentity::public_hash)
    }

    /// `"theuth-link-1" ‖ harness_id` as bytes.
    pub fn prologue(&self) -> Vec<u8> {
        let mut p = Vec::with_capacity(PROTOCOL.len() + self.id.len());
        p.extend_from_slice(PROTOCOL.as_bytes());
        p.extend_from_slice(self.id.as_bytes());
        p
    }

    /// `theuth-link-2` 88-byte prologue: `"theuth-link-2" ‖ harness_id ‖ SHA-256(mlkem_pub)`.
    /// `None` if this identity has no ML-KEM key.
    pub fn prologue_v2(&self) -> Option<[u8; 88]> {
        self.mlkem
            .as_ref()
            .map(|m| prologue_v2_for(&self.public, &m.public))
    }

    /// `theuth-link-3` 120-byte prologue:
    /// `"theuth-link-3" ‖ harness_id ‖ SHA-256(mlkem_pub) ‖ SHA-256(mldsa_pub)`.
    /// `None` unless this identity carries both ML-KEM and ML-DSA keys.
    pub fn prologue_v3(&self) -> Option<[u8; 120]> {
        match (self.mlkem.as_ref(), self.mldsa.as_ref()) {
            (Some(kem), Some(dsa)) => Some(prologue_v3_for(
                &self.public,
                &kem.public,
                &dsa.public_hash(),
            )),
            _ => None,
        }
    }
}

/// Build the 88-byte `theuth-link-2` prologue (241 §4.1):
/// `b"theuth-link-2" (13B) ‖ ASCII(base64url_nopad(resp_x25519_pub)) (43B) ‖ SHA-256(resp_mlkem_pub) (32B)`.
pub fn prologue_v2_for(harness_pub: &[u8; 32], mlkem_pub: &[u8; MLKEM768_PK_LEN]) -> [u8; 88] {
    let id = b64(harness_pub);
    debug_assert_eq!(id.len(), 43);
    let pk_hash = Sha256::digest(mlkem_pub);
    let mut out = [0u8; 88];
    out[..13].copy_from_slice(PROTOCOL_V2.as_bytes());
    out[13..56].copy_from_slice(id.as_bytes());
    out[56..88].copy_from_slice(&pk_hash);
    out
}

/// Build the 120-byte `theuth-link-3` prologue (241 link-3 §3):
/// `b"theuth-link-3" (13B) ‖ ASCII(base64url_nopad(resp_x25519_pub)) (43B) ‖ SHA-256(resp_mlkem_pub) (32B) ‖ mldsa_hash (32B)`.
pub fn prologue_v3_for(
    harness_pub: &[u8; 32],
    mlkem_pub: &[u8; MLKEM768_PK_LEN],
    mldsa_hash: &[u8; 32],
) -> [u8; 120] {
    let id = b64(harness_pub);
    debug_assert_eq!(id.len(), 43);
    let kem_hash = Sha256::digest(mlkem_pub);
    let mut out = [0u8; 120];
    out[..13].copy_from_slice(PROTOCOL_V3.as_bytes());
    out[13..56].copy_from_slice(id.as_bytes());
    out[56..88].copy_from_slice(&kem_hash);
    out[88..120].copy_from_slice(mldsa_hash);
    out
}

/// Compute `SHA-256(mldsa_pub)` (32 bytes).
pub fn mldsa_pub_hash(mldsa_pub: &[u8; MLDSA65_PK_LEN]) -> [u8; 32] {
    Sha256::digest(mldsa_pub).into()
}

/// RFC 5869 HKDF-SHA256 producing a single 32-byte output block (241 §3.2, §4.1):
/// `PRK = HMAC-SHA256(salt, ikm)`, `OKM = HMAC-SHA256(PRK, info ‖ 0x01)`.
pub fn hkdf_sha256_32(salt: &[u8], ikm: &[u8], info: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut extract = Hmac::<Sha256>::new_from_slice(salt).expect("HMAC accepts any key size");
    extract.update(ikm);
    let prk = Zeroizing::new(extract.finalize().into_bytes());

    let mut expand = Hmac::<Sha256>::new_from_slice(&prk).expect("HMAC accepts any key size");
    expand.update(info);
    expand.update(&[0x01]);
    let okm = Zeroizing::new(expand.finalize().into_bytes());
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&okm);
    out
}

/// Derive the `theuth-link-2` pairing Noise `psk2` from `pairing_psk ‖ mlkem_ss` (241 §4.1).
pub fn derive_pair_psk(
    pairing_psk: &[u8; 32],
    mlkem_ss: &[u8; MLKEM768_SS_LEN],
) -> Zeroizing<[u8; 32]> {
    let mut ikm = Zeroizing::new([0u8; 64]);
    ikm[..32].copy_from_slice(pairing_psk);
    ikm[32..].copy_from_slice(mlkem_ss);
    hkdf_sha256_32(HKDF_SALT_V2, ikm.as_slice(), HKDF_INFO_PAIR)
}

/// Derive the `theuth-link-2` session Noise `psk2` from `mlkem_ss` (241 §4.1).
pub fn derive_session_psk(mlkem_ss: &[u8; MLKEM768_SS_LEN]) -> Zeroizing<[u8; 32]> {
    hkdf_sha256_32(HKDF_SALT_V2, mlkem_ss, HKDF_INFO_SESSION)
}

/// Derive the `theuth-link-2` uplink (`NKpsk2`) Noise `psk2` from `mlkem_ss` (241 §4.1).
pub fn derive_uplink_psk(mlkem_ss: &[u8; MLKEM768_SS_LEN]) -> Zeroizing<[u8; 32]> {
    hkdf_sha256_32(HKDF_SALT_V2, mlkem_ss, HKDF_INFO_UPLINK)
}

/// Derive the `theuth-link-3` pairing Noise `psk2` from `pairing_psk ‖ mlkem_ss` (241 link-3 §3).
pub fn derive_pair_psk_v3(
    pairing_psk: &[u8; 32],
    mlkem_ss: &[u8; MLKEM768_SS_LEN],
) -> Zeroizing<[u8; 32]> {
    let mut ikm = Zeroizing::new([0u8; 64]);
    ikm[..32].copy_from_slice(pairing_psk);
    ikm[32..].copy_from_slice(mlkem_ss);
    hkdf_sha256_32(HKDF_SALT_V3, ikm.as_slice(), HKDF_INFO_PAIR)
}

/// Derive the `theuth-link-3` session Noise `psk2` from `mlkem_ss` (241 link-3 §3).
pub fn derive_session_psk_v3(mlkem_ss: &[u8; MLKEM768_SS_LEN]) -> Zeroizing<[u8; 32]> {
    hkdf_sha256_32(HKDF_SALT_V3, mlkem_ss, HKDF_INFO_SESSION)
}

/// Validate a 1,952-byte ML-DSA-65 verifying key per FIPS 204.
pub fn validate_mldsa_pub(pk: &[u8; MLDSA65_PK_LEN]) -> anyhow::Result<pqsig::VerifyingKey> {
    pqsig::VerifyingKey::from_bytes(pk).map_err(|_| anyhow::anyhow!("invalid ML-DSA-65 public key"))
}

/// Decode and FIPS 204-validate a base64url-encoded ML-DSA-65 verifying key.
pub fn decode_mldsa_pub(s: &str) -> Option<[u8; MLDSA65_PK_LEN]> {
    let raw = unb64(s)?;
    let arr: [u8; MLDSA65_PK_LEN] = raw.try_into().ok()?;
    validate_mldsa_pub(&arr).ok()?;
    Some(arr)
}

/// Verify an ML-DSA-65 signature over `tag ‖ body` (`ctx = b""`) under `pk`.
pub fn verify_mldsa_tagged(
    pk: &[u8; MLDSA65_PK_LEN],
    tag: &[u8],
    body: &[u8],
    sig: &[u8; MLDSA65_SIG_LEN],
) -> bool {
    let Ok(vk) = pqsig::VerifyingKey::from_bytes(pk) else {
        return false;
    };
    let Ok(sig) = pqsig::Signature::from_bytes(sig) else {
        return false;
    };
    vk.verify_tagged(tag, body, &sig).is_ok()
}

/// Encode a `theuth-link-3` `EngineAuth` or `DeviceAuth` plaintext frame (241 link-3 §3):
/// - `pk = None`: `0x03 ‖ 0x00 ‖ sig[3309]` (3,311 B)
/// - `pk = Some(pk)`: `0x03 ‖ 0x01 ‖ pk[1952] ‖ sig[3309]` (5,263 B)
pub fn encode_auth_frame(
    pk: Option<&[u8; MLDSA65_PK_LEN]>,
    sig: &[u8; MLDSA65_SIG_LEN],
) -> Vec<u8> {
    let cap = 2 + pk.map_or(0, |_| MLDSA65_PK_LEN) + MLDSA65_SIG_LEN;
    let mut out = Vec::with_capacity(cap);
    out.push(AUTH_VERSION_V3);
    out.push(if pk.is_some() { AUTH_FLAG_PK } else { 0x00 });
    if let Some(pk) = pk {
        out.extend_from_slice(pk);
    }
    out.extend_from_slice(sig);
    out
}

/// Decode and strictly validate a `theuth-link-3` `EngineAuth` or `DeviceAuth` plaintext frame:
/// - version MUST be `0x03` (`AUTH_VERSION_V3`)
/// - reserved flag bits 1..7 MUST be 0
/// - `PK_PRESENT` (`0x01`) MUST equal `expect_pk`
/// - exact byte length MUST match `3311` (`!expect_pk`) or `5263` (`expect_pk`).
pub fn decode_auth_frame(
    plain: &[u8],
    expect_pk: bool,
) -> Option<(Option<[u8; MLDSA65_PK_LEN]>, [u8; MLDSA65_SIG_LEN])> {
    if plain.len() < 2 || plain[0] != AUTH_VERSION_V3 {
        return None;
    }
    let flags = plain[1];
    if (flags & !AUTH_FLAG_PK) != 0 {
        return None;
    }
    let has_pk = (flags & AUTH_FLAG_PK) != 0;
    if has_pk != expect_pk {
        return None;
    }
    if has_pk {
        if plain.len() != 2 + MLDSA65_PK_LEN + MLDSA65_SIG_LEN {
            return None;
        }
        let pk: [u8; MLDSA65_PK_LEN] = plain[2..2 + MLDSA65_PK_LEN].try_into().ok()?;
        let sig: [u8; MLDSA65_SIG_LEN] = plain[2 + MLDSA65_PK_LEN..].try_into().ok()?;
        Some((Some(pk), sig))
    } else {
        if plain.len() != 2 + MLDSA65_SIG_LEN {
            return None;
        }
        let sig: [u8; MLDSA65_SIG_LEN] = plain[2..].try_into().ok()?;
        Some((None, sig))
    }
}

/// Validate a 1,184-byte ML-KEM-768 encapsulation key per FIPS 203 modulus checks.
pub fn validate_mlkem_pub(pk: &[u8; MLKEM768_PK_LEN]) -> anyhow::Result<EncapsulationKey768> {
    let key: ml_kem::Key<EncapsulationKey768> = (*pk).into();
    EncapsulationKey768::new(&key).map_err(|_| anyhow::anyhow!("invalid ML-KEM-768 public key"))
}

/// Decode and FIPS 203-validate a base64url-encoded ML-KEM-768 public key.
pub fn decode_mlkem_pub(s: &str) -> Option<[u8; MLKEM768_PK_LEN]> {
    let raw = unb64(s)?;
    let arr: [u8; MLKEM768_PK_LEN] = raw.try_into().ok()?;
    validate_mlkem_pub(&arr).ok()?;
    Some(arr)
}

/// Encapsulate a fresh random shared secret to `pk` (`(ct[1088], ss[32])`).
pub fn encapsulate_mlkem(
    pk: &[u8; MLKEM768_PK_LEN],
) -> anyhow::Result<([u8; MLKEM768_CT_LEN], Zeroizing<[u8; MLKEM768_SS_LEN]>)> {
    let ek = validate_mlkem_pub(pk)?;
    let (ct, ss) = ek.encapsulate();
    let mut ct_out = [0u8; MLKEM768_CT_LEN];
    ct_out.copy_from_slice(ct.as_slice());
    let mut ss_out = Zeroizing::new([0u8; MLKEM768_SS_LEN]);
    ss_out.copy_from_slice(ss.as_slice());
    Ok((ct_out, ss_out))
}

/// Deterministic ML-KEM-768 encapsulation with caller-supplied randomness `m` (for test vectors).
#[doc(hidden)]
pub fn encapsulate_mlkem_deterministic(
    pk: &[u8; MLKEM768_PK_LEN],
    m: &[u8; 32],
) -> anyhow::Result<([u8; MLKEM768_CT_LEN], Zeroizing<[u8; MLKEM768_SS_LEN]>)> {
    let ek = validate_mlkem_pub(pk)?;
    let m_arr: B32 = (*m).into();
    let (ct, ss) = ek.encapsulate_deterministic(&m_arr);
    let mut ct_out = [0u8; MLKEM768_CT_LEN];
    ct_out.copy_from_slice(ct.as_slice());
    let mut ss_out = Zeroizing::new([0u8; MLKEM768_SS_LEN]);
    ss_out.copy_from_slice(ss.as_slice());
    Ok((ct_out, ss_out))
}

/// X25519 public key for `private` via snow's DH implementation (clamping included).
pub fn public_of(private: &[u8; 32]) -> [u8; 32] {
    let mut dh = DefaultResolver
        .resolve_dh(&DHChoice::Curve25519)
        .expect("snow default resolver provides Curve25519");
    dh.set(private);
    let mut public = [0u8; 32];
    public.copy_from_slice(dh.pubkey());
    public
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    platform::files::create_private(path, bytes)
}

/// Load an `N`-byte PQ seed file (`identity.mlkem` or `identity.mldsa`), creating it atomically
/// when missing (write to 0600 sibling temp file, fsync, `hard_link` to preserve `AlreadyExists`
/// race semantics, then unlink temp). A 0-byte or wrong-length file is treated as corrupt (e.g.
/// a crash during an older write) and regenerated atomically with a warning.
fn load_or_create_seed<const N: usize>(
    dir: &Path,
    seed_path: &Path,
    label: &str,
) -> anyhow::Result<Zeroizing<[u8; N]>> {
    let parse = |bytes: &[u8]| -> Option<Zeroizing<[u8; N]>> {
        if bytes.len() != N {
            return None;
        }
        let mut seed = Zeroizing::new([0u8; N]);
        seed.copy_from_slice(bytes);
        Some(seed)
    };
    let regenerate = |reason: &str, len: usize| -> anyhow::Result<Zeroizing<[u8; N]>> {
        tracing::warn!(
            path = %seed_path.display(),
            len,
            expected = N,
            "{reason}; regenerating"
        );
        let mut seed = Zeroizing::new([0u8; N]);
        rand::fill(&mut *seed);
        std::fs::create_dir_all(dir)?;
        replace_private_atomic(seed_path, seed.as_slice())?;
        Ok(seed)
    };

    match std::fs::read(seed_path) {
        Ok(raw) => {
            let raw = Zeroizing::new(raw);
            if let Some(seed) = parse(&raw) {
                Ok(seed)
            } else {
                regenerate(&format!("corrupt {label}"), raw.len())
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut seed = Zeroizing::new([0u8; N]);
            rand::fill(&mut *seed);
            std::fs::create_dir_all(dir)?;
            match create_private_atomic(seed_path, seed.as_slice()) {
                Ok(()) => Ok(seed),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let raw = Zeroizing::new(std::fs::read(seed_path)?);
                    if let Some(winner) = parse(&raw) {
                        Ok(winner)
                    } else {
                        regenerate(&format!("corrupt {label} after creation race"), raw.len())
                    }
                }
                Err(e) => Err(e.into()),
            }
        }
        Err(e) => Err(e.into()),
    }
}

fn write_temp_private_synced(
    dir_sibling: &Path,
    bytes: &[u8],
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let base = dir_sibling.file_name().unwrap_or_default();

    loop {
        let mut name = std::ffi::OsString::from(".");
        name.push(base);
        name.push(format!(
            ".{pid}.{}.tmp",
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let tmp = dir_sibling.with_file_name(name);
        let open_res = {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            opts.open(&tmp)
        };
        match open_res {
            Ok(mut f) => {
                let res = (|| -> std::io::Result<()> {
                    #[cfg(not(unix))]
                    platform::files::set_private(&tmp)?;
                    f.write_all(bytes)?;
                    f.sync_all()?;
                    Ok(())
                })();
                if let Err(e) = res {
                    drop(f);
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                return Ok(tmp);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Atomically publish `bytes` at `path` (0600, synced) with `AlreadyExists` semantics
/// via `hard_link(tmp, path)` + `remove_file(tmp)`.
fn create_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = write_temp_private_synced(path, bytes)?;
    let link_res = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    link_res
}

/// Atomically replace an existing corrupt file at `path` (0600, synced) via `rename`.
fn replace_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = write_temp_private_synced(path, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// `Noise_<pattern>_25519_AESGCM_SHA256` params.
pub fn params(pattern: &str) -> anyhow::Result<snow::params::NoiseParams> {
    format!("Noise_{pattern}_{SUITE}")
        .parse()
        .map_err(|e| anyhow::anyhow!("noise params: {e}"))
}

/// base64url without padding.
pub fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Inverse of [`b64`].
pub fn unb64(s: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s).ok()
}

/// Unix milliseconds now.
pub fn now_ms() -> u64 {
    platform::time::now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_round_trips_through_disk() {
        let dir = std::env::temp_dir().join(format!("theuth-link-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = Identity::load_or_create(&dir).unwrap();
        let b = Identity::load_or_create(&dir).unwrap();
        assert_eq!(a.public, b.public);
        assert_eq!(a.id.len(), 43);
        // snow's keypair public must equal our derivation from the stored scalar.
        let kp = snow::Builder::new(params("NK").unwrap())
            .generate_keypair()
            .unwrap();
        let private: [u8; 32] = kp.private.as_slice().try_into().unwrap();
        assert_eq!(public_of(&private).as_slice(), kp.public.as_slice());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 241 review fix 5: a 0-byte or truncated `identity.mlkem` is regenerated atomically
    /// without failing startup or altering the X25519 `identity`, with 0600 perms and no
    /// leftover temp files.
    #[test]
    fn corrupt_zero_byte_mlkem_file_is_regenerated_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let initial = Identity::load_or_create(dir.path()).unwrap();
        let mlkem_path = dir.path().join("identity.mlkem");
        assert_eq!(std::fs::metadata(&mlkem_path).unwrap().len(), 64);

        // Truncate identity.mlkem to 0 bytes (simulating a crash mid-create).
        std::fs::write(&mlkem_path, b"").unwrap();
        let recovered = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(
            recovered.public, initial.public,
            "X25519 identity preserved"
        );
        assert_eq!(recovered.id, initial.id);
        let recovered_pk = *recovered.mlkem_public().expect("mlkem regenerated");
        assert_eq!(std::fs::metadata(&mlkem_path).unwrap().len(), 64);

        // Reloading reads the newly regenerated key stably.
        let reloaded = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(reloaded.mlkem_public(), Some(&recovered_pk));

        // Wrong-length (non-zero) corrupt file is also regenerated.
        std::fs::write(&mlkem_path, b"short").unwrap();
        let recovered2 = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(recovered2.public, initial.public);
        assert_eq!(std::fs::metadata(&mlkem_path).unwrap().len(), 64);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&mlkem_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "identity.mlkem must be owner-only 0600");
        }

        // No leftover `.identity.mlkem.*.tmp` files.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    /// 241 link-3 §3: a 0-byte or truncated `identity.mldsa` is regenerated atomically
    /// without failing startup or altering `identity` or `identity.mlkem`, with 0600 perms
    /// and no leftover temp files.
    #[test]
    fn corrupt_zero_byte_mldsa_file_is_regenerated_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let initial = Identity::load_or_create(dir.path()).unwrap();
        let mldsa_path = dir.path().join("identity.mldsa");
        assert_eq!(
            std::fs::metadata(&mldsa_path).unwrap().len(),
            MLDSA65_SEED_LEN as u64
        );

        std::fs::write(&mldsa_path, b"").unwrap();
        let recovered = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(
            recovered.public, initial.public,
            "X25519 identity preserved"
        );
        assert_eq!(
            recovered.mlkem_public(),
            initial.mlkem_public(),
            "ML-KEM identity preserved"
        );
        let recovered_pk = *recovered.mldsa_public().expect("mldsa regenerated");
        assert_eq!(
            std::fs::metadata(&mldsa_path).unwrap().len(),
            MLDSA65_SEED_LEN as u64
        );

        let reloaded = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(reloaded.mldsa_public(), Some(&recovered_pk));

        std::fs::write(&mldsa_path, b"short").unwrap();
        let recovered2 = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(recovered2.public, initial.public);
        assert_eq!(
            std::fs::metadata(&mldsa_path).unwrap().len(),
            MLDSA65_SEED_LEN as u64
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&mldsa_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "identity.mldsa must be owner-only 0600");
        }

        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }
}
