//! Harness X25519 + ML-KEM-768 identity (`<data_dir>/link/identity` and
//! `<data_dir>/link/identity.mlkem`, 31 §4.1, 241 §3.5) and the Noise / HKDF
//! constants every handshake shares.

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
/// WebSocket `Sec-WebSocket-Protocol` offer order for v2-capable clients/uplinks (241 §4.1).
pub const SUBPROTOCOLS: &str = "theuth-link-2, theuth-link-1";

/// FIPS 203 ML-KEM-768 seed length (`d ‖ z`, bytes).
pub const MLKEM768_SEED_LEN: usize = 64;
/// FIPS 203 ML-KEM-768 encapsulation (public) key length (bytes).
pub const MLKEM768_PK_LEN: usize = 1184;
/// FIPS 203 ML-KEM-768 ciphertext length (bytes).
pub const MLKEM768_CT_LEN: usize = 1088;
/// FIPS 203 ML-KEM-768 shared secret length (bytes).
pub const MLKEM768_SS_LEN: usize = 32;

/// RFC 5869 HKDF-SHA256 salt for `theuth-link-2` (241 §4.1).
pub const HKDF_SALT_V2: &[u8] = b"theuth-link-2";
/// HKDF `info` for `theuth-link-2` pairing handshakes (`IKpsk2`).
pub const HKDF_INFO_PAIR: &[u8] = b"pair";
/// HKDF `info` for `theuth-link-2` session handshakes (`IKpsk2`).
pub const HKDF_INFO_SESSION: &[u8] = b"session";
/// HKDF `info` for `theuth-link-2` relay uplink handshakes (`NKpsk2`).
pub const HKDF_INFO_UPLINK: &[u8] = b"uplink";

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
    pub fn from_seed(seed: [u8; MLKEM768_SEED_LEN]) -> Self {
        let dk = DecapsulationKey768::from_seed(seed.into());
        let ek_bytes = dk.encapsulation_key().to_bytes();
        let mut public = [0u8; MLKEM768_PK_LEN];
        public.copy_from_slice(ek_bytes.as_slice());
        Self {
            seed: Zeroizing::new(seed),
            dk,
            public,
        }
    }

    /// Generate a fresh random ML-KEM-768 keypair.
    pub fn generate() -> Self {
        let mut seed = Zeroizing::new([0u8; MLKEM768_SEED_LEN]);
        rand::fill(&mut *seed);
        Self::from_seed(*seed)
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
        let mut out = [0u8; MLKEM768_SS_LEN];
        out.copy_from_slice(ss.as_slice());
        Zeroizing::new(out)
    }
}

/// The harness static keypair and its derived id (plus optional independent ML-KEM-768 keypair).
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
}

impl Identity {
    /// Load `<dir>/identity` (32B X25519) and `<dir>/identity.mlkem` (64B FIPS 203 seed),
    /// lazily creating either file owner-only (`0600`) when absent.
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
        let mlkem_seed: Zeroizing<[u8; MLKEM768_SEED_LEN]> = match std::fs::read(&mlkem_path) {
            Ok(bytes) => {
                let bytes = Zeroizing::new(bytes);
                let arr: [u8; MLKEM768_SEED_LEN] = bytes.as_slice().try_into().map_err(|_| {
                    anyhow::anyhow!(
                        "{}: expected {MLKEM768_SEED_LEN} bytes",
                        mlkem_path.display()
                    )
                })?;
                Zeroizing::new(arr)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut seed = Zeroizing::new([0u8; MLKEM768_SEED_LEN]);
                rand::fill(&mut *seed);
                std::fs::create_dir_all(dir)?;
                match write_private(&mlkem_path, seed.as_slice()) {
                    Ok(()) => seed,
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        let bytes = Zeroizing::new(std::fs::read(&mlkem_path)?);
                        let arr: [u8; MLKEM768_SEED_LEN] =
                            bytes.as_slice().try_into().map_err(|_| {
                                anyhow::anyhow!(
                                    "{}: expected {MLKEM768_SEED_LEN} bytes",
                                    mlkem_path.display()
                                )
                            })?;
                        Zeroizing::new(arr)
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            Err(e) => return Err(e.into()),
        };

        Ok(Self::from_private_and_mlkem(private, *mlkem_seed))
    }

    /// Derive public key and id from a private X25519 scalar (link-1-only: `mlkem = None`).
    pub fn from_private(private: [u8; 32]) -> Self {
        let public = public_of(&private);
        Self {
            private,
            public,
            id: b64(&public),
            mlkem: None,
        }
    }

    /// Derive an X25519 + ML-KEM-768 identity from both private seeds.
    pub fn from_private_and_mlkem(private: [u8; 32], mlkem_seed: [u8; MLKEM768_SEED_LEN]) -> Self {
        let public = public_of(&private);
        Self {
            private,
            public,
            id: b64(&public),
            mlkem: Some(MlKemIdentity::from_seed(mlkem_seed)),
        }
    }

    /// Derive an identity from a private X25519 scalar and an optional ML-KEM-768 seed.
    pub fn from_private_with_opt_mlkem(
        private: [u8; 32],
        mlkem_seed: Option<[u8; MLKEM768_SEED_LEN]>,
    ) -> Self {
        match mlkem_seed {
            Some(seed) => Self::from_private_and_mlkem(private, seed),
            None => Self::from_private(private),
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

/// RFC 5869 HKDF-SHA256 producing a single 32-byte output block (241 §3.2, §4.1):
/// `PRK = HMAC-SHA256(salt, ikm)`, `OKM = HMAC-SHA256(PRK, info ‖ 0x01)`.
pub fn hkdf_sha256_32(salt: &[u8], ikm: &[u8], info: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut extract = Hmac::<Sha256>::new_from_slice(salt).expect("HMAC accepts any key size");
    extract.update(ikm);
    let prk = Zeroizing::new(extract.finalize().into_bytes());

    let mut expand = Hmac::<Sha256>::new_from_slice(&prk).expect("HMAC accepts any key size");
    expand.update(info);
    expand.update(&[0x01]);
    let okm = expand.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&okm);
    Zeroizing::new(out)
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
    let mut ss_out = [0u8; MLKEM768_SS_LEN];
    ss_out.copy_from_slice(ss.as_slice());
    Ok((ct_out, Zeroizing::new(ss_out)))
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
    let mut ss_out = [0u8; MLKEM768_SS_LEN];
    ss_out.copy_from_slice(ss.as_slice());
    Ok((ct_out, Zeroizing::new(ss_out)))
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
}
