//! This engine's iroh identity: `<data_dir>/mesh/identity` holds the 32-byte
//! Ed25519 secret (owner-only), created on first run (67 §4.1), and
//! `<data_dir>/mesh/identity-mldsa` holds the sibling 32-byte ML-DSA-65 seed
//! (design 241 §3.1). The engine id is the Ed25519 public key in iroh's text form.

use std::path::Path;
use std::sync::OnceLock;

use anyhow::Context as _;
#[cfg(not(target_os = "ios"))]
use iroh::SecretKey;

use crate::types::EngineId;

/// Minimal 32-byte secret key stub on iOS (where `iroh` is gated out).
#[cfg(target_os = "ios")]
#[derive(Clone)]
pub struct SecretKey(zeroize::Zeroizing<[u8; 32]>);

#[cfg(target_os = "ios")]
impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretKey(<redacted>)")
    }
}

#[cfg(target_os = "ios")]
impl SecretKey {
    /// Construct a secret key from 32 raw bytes.
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        Self(zeroize::Zeroizing::new(*bytes))
    }

    /// Generate 32 random secret bytes.
    pub fn generate() -> Self {
        Self(zeroize::Zeroizing::new(rand::random()))
    }

    /// Raw 32-byte representation.
    pub fn to_bytes(&self) -> [u8; 32] {
        *self.0
    }

    /// Deterministic public identifier derived via SHA-256 so the secret never leaves the process.
    pub fn public(&self) -> PublicKey {
        use sha2::Digest as _;
        let digest: [u8; 32] = sha2::Sha256::digest(*self.0).into();
        PublicKey(digest)
    }

    /// Stub signature on iOS (mesh signing is unavailable without `iroh`).
    pub fn sign(&self, _msg: &[u8]) -> Signature {
        Signature([0u8; 64])
    }
}

/// Minimal 32-byte public identifier stub on iOS (where `iroh` is gated out).
#[cfg(target_os = "ios")]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PublicKey([u8; 32]);

#[cfg(target_os = "ios")]
impl PublicKey {
    /// Construct a public key from 32 raw bytes.
    pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self, String> {
        Ok(Self(*bytes))
    }

    /// Raw 32-byte representation.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Short hex prefix for logging.
    pub fn fmt_short(&self) -> String {
        let s = self.to_string();
        s[..10.min(s.len())].to_owned()
    }

    /// Stub signature verification on iOS (always unsupported).
    pub fn verify(&self, _msg: &[u8], _sig: &Signature) -> Result<(), String> {
        Err("signature verification is unavailable on iOS".into())
    }
}

#[cfg(target_os = "ios")]
impl std::fmt::Display for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&data_encoding::HEXLOWER.encode(&self.0))
    }
}

#[cfg(target_os = "ios")]
impl std::fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PublicKey").field(&self.to_string()).finish()
    }
}

#[cfg(target_os = "ios")]
impl std::str::FromStr for PublicKey {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = data_encoding::HEXLOWER_PERMISSIVE
            .decode(s.as_bytes())
            .map_err(|e| format!("invalid public key hex: {e}"))?;
        let arr: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| "public key must be 32 bytes".to_owned())?;
        Ok(Self(arr))
    }
}

#[cfg(target_os = "ios")]
impl serde::Serialize for PublicKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

#[cfg(target_os = "ios")]
impl<'de> serde::Deserialize<'de> for PublicKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Minimal 64-byte signature stub on iOS (where `iroh` is gated out).
#[cfg(target_os = "ios")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signature([u8; 64]);

#[cfg(target_os = "ios")]
impl Signature {
    /// Construct a signature from 64 raw bytes.
    pub fn from_bytes(bytes: &[u8; 64]) -> Self {
        Self(*bytes)
    }

    /// Raw 64-byte representation.
    pub fn to_bytes(self) -> [u8; 64] {
        self.0
    }
}

/// File name of the 32-byte ML-DSA-65 seed sibling to `identity` (design 241 §3.1).
pub const MLDSA_FILE: &str = "identity-mldsa";

/// The secret keys and when the identity was first created (the engine's "first
/// seen", the probation clock of 67 §4.5 — anchored strictly to `identity`).
pub struct Identity {
    /// Signs the endpoint's TLS certificate; never leaves the process.
    pub secret: SecretKey,
    /// Post-quantum ML-DSA-65 signing key (241 §3.1); never leaves the process.
    pub pq_secret: pqsig::SigningKey,
    /// Creation time of the Ed25519 `identity` file (ms since epoch).
    pub first_seen_ms: u64,
    /// Cached mutual cross-signature binding between `secret` and `pq_secret`.
    pq_binding: OnceLock<pqsig::IdentityBinding>,
}

/// Load `<dir>/identity-mldsa` or create it (32 random seed bytes, mode 0600).
pub fn load_or_create_pq(dir: &Path) -> anyhow::Result<pqsig::SigningKey> {
    let path = dir.join(MLDSA_FILE);
    let decode = |bytes: Vec<u8>| -> anyhow::Result<pqsig::SigningKey> {
        let bytes = zeroize::Zeroizing::new(bytes);
        let seed: [u8; pqsig::SEED_LEN] = bytes.as_slice().try_into().map_err(|_| {
            anyhow::anyhow!("{}: expected {} bytes", path.display(), pqsig::SEED_LEN)
        })?;
        let seed = zeroize::Zeroizing::new(seed);
        Ok(pqsig::SigningKey::from_seed(&seed))
    };
    match std::fs::read(&path) {
        Ok(bytes) => decode(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let pq_secret = pqsig::SigningKey::generate();
            let seed = pq_secret.to_seed();
            platform::files::private_dir(dir)?;
            match platform::files::create_private(&path, &*seed) {
                Ok(()) => Ok(pq_secret),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let bytes = std::fs::read(&path)
                        .with_context(|| format!("read {}", path.display()))?;
                    decode(bytes)
                }
                Err(err) => Err(err).with_context(|| format!("create {}", path.display())),
            }
        }
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Read the engine id from `<dir>/identity` without creating any files.
pub fn load_ed25519_id(dir: &Path) -> Option<EngineId> {
    let bytes = zeroize::Zeroizing::new(std::fs::read(dir.join("identity")).ok()?);
    let raw: [u8; 32] = bytes.as_slice().try_into().ok()?;
    let secret = SecretKey::from_bytes(&raw);
    Some(EngineId(secret.public().to_string()))
}

/// Compute the mutual Ed25519 + ML-DSA-65 [`pqsig::IdentityBinding`] for `(secret, pq_secret)`.
pub fn compute_binding(
    secret: &SecretKey,
    pq_secret: &pqsig::SigningKey,
) -> pqsig::IdentityBinding {
    let ed_pk = *secret.public().as_bytes();
    pqsig::IdentityBinding::create(&ed_pk, |msg| secret.sign(msg).to_bytes(), pq_secret)
}

/// Verify a peer's [`pqsig::IdentityBinding`] against its expected Ed25519 [`iroh::EndpointId`],
/// requiring BOTH the Ed25519 and ML-DSA-65 cross-signatures to pass.
#[cfg(not(target_os = "ios"))]
pub fn verify_binding(
    binding: &pqsig::IdentityBinding,
    expected: &iroh::EndpointId,
) -> Result<pqsig::VerifyingKey, pqsig::PqError> {
    binding.verify(expected.as_bytes(), |msg, sig_bytes| {
        expected
            .verify(msg, &iroh::Signature::from_bytes(sig_bytes))
            .is_ok()
    })
}

/// Verify a peer's [`pqsig::IdentityBinding`] against its expected [`PublicKey`] (iOS stub).
#[cfg(target_os = "ios")]
pub fn verify_binding(
    binding: &pqsig::IdentityBinding,
    expected: &PublicKey,
) -> Result<pqsig::VerifyingKey, pqsig::PqError> {
    binding.verify(expected.as_bytes(), |msg, sig_bytes| {
        expected
            .verify(msg, &Signature::from_bytes(sig_bytes))
            .is_ok()
    })
}

impl Identity {
    /// Load `<dir>/identity` and `<dir>/identity-mldsa` or create them (32 random bytes each,
    /// mode 0600). `first_seen_ms` remains anchored solely to `identity`.
    pub fn load_or_create(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join("identity");
        let secret = match std::fs::read(&path) {
            Ok(bytes) => {
                let bytes = zeroize::Zeroizing::new(bytes);
                let bytes: [u8; 32] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("{}: expected 32 bytes", path.display()))?;
                SecretKey::from_bytes(&bytes)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let secret = SecretKey::generate();
                platform::files::private_dir(dir)?;
                platform::files::create_private(&path, &secret.to_bytes())
                    .with_context(|| format!("create {}", path.display()))?;
                secret
            }
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        let first_seen_ms = std::fs::metadata(&path)
            .ok()
            .and_then(|m| m.created().or_else(|_| m.modified()).ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or_else(now_ms, |d| d.as_millis() as u64);
        let pq_secret = load_or_create_pq(dir)?;
        Ok(Self {
            secret,
            pq_secret,
            first_seen_ms,
            pq_binding: OnceLock::new(),
        })
    }

    /// The Ed25519 public key as text.
    pub fn id(&self) -> EngineId {
        EngineId(self.secret.public().to_string())
    }

    /// The ML-DSA-65 verifying (public) key.
    pub fn pq_public(&self) -> pqsig::VerifyingKey {
        self.pq_secret.verifying_key()
    }

    /// Mutual Ed25519 + ML-DSA-65 identity binding, computed once and cached.
    pub fn pq_binding(&self) -> &pqsig::IdentityBinding {
        self.pq_binding
            .get_or_init(|| compute_binding(&self.secret, &self.pq_secret))
    }
}

/// Unix milliseconds now.
pub fn now_ms() -> u64 {
    platform::time::now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_then_load_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let a = Identity::load_or_create(dir.path()).unwrap();
        let b = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(a.id(), b.id());
        assert_eq!(a.pq_public(), b.pq_public());
        assert_eq!(a.pq_binding(), b.pq_binding());
        assert_eq!(a.first_seen_ms, b.first_seen_ms);
        assert_eq!(
            std::fs::read(dir.path().join("identity")).unwrap().len(),
            32
        );
        assert_eq!(
            std::fs::read(dir.path().join(MLDSA_FILE)).unwrap().len(),
            pqsig::SEED_LEN
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.path().join(MLDSA_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "identity-mldsa must be mode 0600");
        }
    }

    #[test]
    fn upgrade_existing_identity_keeps_first_seen_ms_and_read_only_id_does_not_create_mldsa() {
        let dir = tempfile::tempdir().unwrap();
        let ed = SecretKey::generate();
        let id_path = dir.path().join("identity");
        platform::files::create_private(&id_path, &ed.to_bytes()).unwrap();
        let expected_first_seen = std::fs::metadata(&id_path)
            .unwrap()
            .created()
            .or_else(|_| std::fs::metadata(&id_path).unwrap().modified())
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;

        // Read-only lookup must not create identity-mldsa.
        assert_eq!(
            load_ed25519_id(dir.path()),
            Some(EngineId(ed.public().to_string()))
        );
        assert!(!dir.path().join(MLDSA_FILE).exists());

        // Wait briefly so identity-mldsa has a strictly newer timestamp than identity.
        std::thread::sleep(std::time::Duration::from_millis(25));
        let loaded = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(loaded.id(), EngineId(ed.public().to_string()));
        assert_eq!(
            loaded.first_seen_ms, expected_first_seen,
            "first_seen_ms must stay anchored to identity, not identity-mldsa"
        );
        assert!(dir.path().join(MLDSA_FILE).exists());

        // Reload stays stable.
        let reloaded = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(reloaded.pq_public(), loaded.pq_public());
        assert_eq!(reloaded.first_seen_ms, expected_first_seen);
    }

    #[test]
    fn corrupt_mldsa_file_fails_to_load() {
        let dir = tempfile::tempdir().unwrap();
        let _ = Identity::load_or_create(dir.path()).unwrap();
        std::fs::write(dir.path().join(MLDSA_FILE), [0u8; 16]).unwrap();
        assert!(Identity::load_or_create(dir.path()).is_err());
    }

    #[cfg(not(target_os = "ios"))]
    #[test]
    fn pq_binding_is_cached_verifies_and_rejects_tamper() {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let b1 = id.pq_binding();
        let b2 = id.pq_binding();
        assert!(std::ptr::eq(b1, b2), "pq_binding must be cached");

        let expected = id.secret.public();
        assert_eq!(verify_binding(b1, &expected), Ok(id.pq_public()));

        // Wrong expected Ed25519 key.
        let other = SecretKey::generate().public();
        assert_eq!(
            verify_binding(b1, &other),
            Err(pqsig::PqError::VerifyFailed)
        );

        // Tamper Ed25519 signature.
        let mut bad_ed = b1.clone();
        let mut sig_ed = data_encoding::BASE64URL_NOPAD
            .decode(bad_ed.sig_ed25519.as_bytes())
            .unwrap();
        sig_ed[0] ^= 0x01;
        bad_ed.sig_ed25519 = data_encoding::BASE64URL_NOPAD.encode(&sig_ed);
        assert_eq!(
            verify_binding(&bad_ed, &expected),
            Err(pqsig::PqError::VerifyFailed)
        );

        // Tamper ML-DSA-65 signature.
        let mut bad_pq = b1.clone();
        let mut sig_pq = data_encoding::BASE64URL_NOPAD
            .decode(bad_pq.sig_mldsa.as_bytes())
            .unwrap();
        sig_pq[0] ^= 0x01;
        bad_pq.sig_mldsa = data_encoding::BASE64URL_NOPAD.encode(&sig_pq);
        assert_eq!(
            verify_binding(&bad_pq, &expected),
            Err(pqsig::PqError::VerifyFailed)
        );

        // Tamper ML-DSA-65 public key.
        let mut bad_pk = b1.clone();
        let other_pq = pqsig::SigningKey::generate().verifying_key();
        bad_pk.mldsa_pk = other_pq.to_b64url();
        assert_eq!(
            verify_binding(&bad_pk, &expected),
            Err(pqsig::PqError::VerifyFailed)
        );

        // Unsupported version.
        let mut bad_ver = b1.clone();
        bad_ver.v = 2;
        assert_eq!(
            verify_binding(&bad_ver, &expected),
            Err(pqsig::PqError::InvalidEncoding)
        );
    }
}
