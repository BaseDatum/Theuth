//! Hybrid post-quantum signature primitives for theuth (design 241).
//!
//! This leaf crate wraps FIPS 204 **ML-DSA-65** (`ml-dsa`) with zero internal theuth
//! crate dependencies so standalone binaries such as `theuth-share-edge` and
//! `share-proto` can verify post-quantum signatures without pulling in the rest of
//! the workspace.
//!
//! # Signing convention
//!
//! All signatures use FIPS 204 Algorithm 2 deterministic signing with an empty
//! context string (`ctx = b""`) and caller-supplied domain-separation tags prepended
//! to the message (`tag || body`).

use std::fmt;

use data_encoding::{BASE64, BASE64_NOPAD, BASE64URL, BASE64URL_NOPAD};
use ml_dsa::{
    EncodedVerifyingKey, Keypair as _, MlDsa65, Seed,
    signature::{MultipartSigner as _, MultipartVerifier as _, Signer as _, Verifier as _},
};
use sha2::{Digest as _, Sha256};
use zeroize::{ZeroizeOnDrop, Zeroizing};

/// ML-DSA-65 seed length in bytes (32 B).
pub const SEED_LEN: usize = 32;

/// ML-DSA-65 encoded public (verifying) key length in bytes (1,952 B).
pub const PK_LEN: usize = 1952;

/// ML-DSA-65 encoded signature length in bytes (3,309 B).
pub const SIG_LEN: usize = 3309;

/// Domain-separation tag for the Ed25519 signature inside [`IdentityBinding`].
pub const BIND_ED25519_TAG: &[u8] = b"theuth/mesh/pq-bind/ed25519/1\0";

/// Domain-separation tag for the ML-DSA-65 signature inside [`IdentityBinding`].
pub const BIND_MLDSA65_TAG: &[u8] = b"theuth/mesh/pq-bind/mldsa65/1\0";

/// Domain-separation tag for v1 ML-DSA-65 release artifact signatures.
pub const RELEASE_TAG_V1: &[u8] = b"theuth/release/ml-dsa-65/1\0";

/// Wire-level signature algorithm identifier used by algorithm-agile envelopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SigAlg {
    /// Classical Ed25519 signature (`"ed25519"`).
    Ed25519,
    /// Post-quantum FIPS 204 ML-DSA-65 signature (`"ml-dsa-65"`).
    #[serde(rename = "ml-dsa-65")]
    MlDsa65,
}

/// Errors returned by ML-DSA-65 key parsing, signature decoding, and verification.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PqError {
    /// Seed byte slice did not match [`SEED_LEN`].
    #[error("invalid ML-DSA-65 seed length")]
    InvalidSeedLength,
    /// Public key bytes did not match [`PK_LEN`] or failed decoding.
    #[error("invalid ML-DSA-65 public key")]
    InvalidPublicKey,
    /// Signature bytes did not match [`SIG_LEN`] or failed FIPS 204 decoding.
    #[error("invalid ML-DSA-65 signature")]
    InvalidSignature,
    /// Cryptographic signature or identity-binding verification failed.
    #[error("ML-DSA-65 signature verification failed")]
    VerifyFailed,
    /// Base64/base64url text or envelope version encoding was invalid.
    #[error("invalid encoding")]
    InvalidEncoding,
}

/// ML-DSA-65 signing (private) key.
///
/// Key material (both the 32-byte seed and the expanded key) is zeroized on drop.
#[derive(Clone)]
pub struct SigningKey {
    inner: ml_dsa::SigningKey<MlDsa65>,
}

impl ZeroizeOnDrop for SigningKey {}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey").finish_non_exhaustive()
    }
}

impl SigningKey {
    /// Generate a fresh random ML-DSA-65 signing key from the OS/thread CSPRNG.
    #[must_use]
    pub fn generate() -> Self {
        let seed = Zeroizing::new(rand::random::<[u8; SEED_LEN]>());
        Self::from_seed(&seed)
    }

    /// Deterministically derive an ML-DSA-65 signing key from a 32-byte seed.
    #[must_use]
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> Self {
        let seed_arr = Zeroizing::new(Seed::from(*seed));
        Self {
            inner: ml_dsa::SigningKey::<MlDsa65>::from_seed(&seed_arr),
        }
    }

    /// Export the 32-byte seed wrapped in [`Zeroizing`].
    #[must_use]
    pub fn to_seed(&self) -> Zeroizing<[u8; SEED_LEN]> {
        let mut out = Zeroizing::new([0u8; SEED_LEN]);
        out.copy_from_slice(self.inner.as_seed().as_slice());
        out
    }

    /// Return the corresponding ML-DSA-65 verifying (public) key.
    #[must_use]
    pub fn verifying_key(&self) -> VerifyingKey {
        VerifyingKey {
            inner: self.inner.verifying_key(),
        }
    }

    /// Sign `msg` using deterministic FIPS 204 Algorithm 2 with empty context (`ctx = b""`).
    #[must_use]
    pub fn sign(&self, msg: &[u8]) -> Signature {
        Signature {
            inner: self.inner.sign(msg),
        }
    }

    /// Sign `tag || body` using deterministic FIPS 204 Algorithm 2 with empty context (`ctx = b""`).
    #[must_use]
    pub fn sign_tagged(&self, tag: &[u8], body: &[u8]) -> Signature {
        Signature {
            inner: self.inner.multipart_sign(&[tag, body]),
        }
    }
}

/// ML-DSA-65 verifying (public) key (1,952 bytes encoded).
#[derive(Clone, PartialEq, Hash)]
pub struct VerifyingKey {
    inner: ml_dsa::VerifyingKey<MlDsa65>,
}

impl Eq for VerifyingKey {}

impl fmt::Debug for VerifyingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digest = self.sha256();
        write!(
            f,
            "VerifyingKey({:02x}{:02x}{:02x}{:02x}..)",
            digest[0], digest[1], digest[2], digest[3]
        )
    }
}

impl VerifyingKey {
    /// Decode a verifying key from raw bytes.
    ///
    /// Strictly requires `bytes.len() == PK_LEN` (1,952 bytes).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PqError> {
        let enc = EncodedVerifyingKey::<MlDsa65>::try_from(bytes)
            .map_err(|_| PqError::InvalidPublicKey)?;
        Ok(Self {
            inner: ml_dsa::VerifyingKey::<MlDsa65>::decode(&enc),
        })
    }

    /// Encode this verifying key into its 1,952-byte FIPS 204 representation.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; PK_LEN] {
        let enc = self.inner.encode();
        let mut out = [0u8; PK_LEN];
        out.copy_from_slice(enc.as_slice());
        out
    }

    /// Encode this verifying key as unpadded base64url.
    #[must_use]
    pub fn to_b64url(&self) -> String {
        BASE64URL_NOPAD.encode(&self.to_bytes())
    }

    /// Decode a verifying key from unpadded base64url.
    pub fn from_b64url(s: &str) -> Result<Self, PqError> {
        let bytes = BASE64URL_NOPAD
            .decode(s.as_bytes())
            .map_err(|_| PqError::InvalidEncoding)?;
        Self::from_bytes(&bytes)
    }

    /// Compute the SHA-256 fingerprint of the 1,952-byte encoded verifying key.
    #[must_use]
    pub fn sha256(&self) -> [u8; 32] {
        Sha256::digest(self.to_bytes()).into()
    }

    /// Verify a signature over `msg` with empty context (`ctx = b""`).
    pub fn verify(&self, msg: &[u8], sig: &Signature) -> Result<(), PqError> {
        self.inner
            .verify(msg, &sig.inner)
            .map_err(|_| PqError::VerifyFailed)
    }

    /// Verify a signature over `tag || body` with empty context (`ctx = b""`).
    pub fn verify_tagged(&self, tag: &[u8], body: &[u8], sig: &Signature) -> Result<(), PqError> {
        self.inner
            .multipart_verify(&[tag, body], &sig.inner)
            .map_err(|_| PqError::VerifyFailed)
    }
}

/// ML-DSA-65 signature (3,309 bytes encoded).
#[derive(Clone, PartialEq, Hash)]
pub struct Signature {
    inner: ml_dsa::Signature<MlDsa65>,
}

impl Eq for Signature {}

impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Signature").field("len", &SIG_LEN).finish()
    }
}

impl Signature {
    /// Decode a signature from raw bytes.
    ///
    /// Strictly requires `bytes.len() == SIG_LEN` (3,309 bytes) and validates FIPS 204
    /// norm and hint invariants via `ml_dsa::Signature::decode`.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PqError> {
        if bytes.len() != SIG_LEN {
            return Err(PqError::InvalidSignature);
        }
        let inner =
            ml_dsa::Signature::<MlDsa65>::try_from(bytes).map_err(|_| PqError::InvalidSignature)?;
        Ok(Self { inner })
    }

    /// Encode this signature into its 3,309-byte FIPS 204 representation.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; SIG_LEN] {
        let enc = self.inner.encode();
        let mut out = [0u8; SIG_LEN];
        out.copy_from_slice(enc.as_slice());
        out
    }

    /// Encode this signature as unpadded base64url.
    #[must_use]
    pub fn to_b64url(&self) -> String {
        BASE64URL_NOPAD.encode(&self.to_bytes())
    }

    /// Decode a signature from unpadded base64url.
    pub fn from_b64url(s: &str) -> Result<Self, PqError> {
        let bytes = BASE64URL_NOPAD
            .decode(s.as_bytes())
            .map_err(|_| PqError::InvalidEncoding)?;
        Self::from_bytes(&bytes)
    }
}

/// Mutual cross-signature binding an Ed25519 public key to an ML-DSA-65 public key.
///
/// Both keys sign `ed25519_pk || mldsa_pk` under distinct domain-separation tags:
/// - Ed25519 signs [`BIND_ED25519_TAG`] `|| ed25519_pk || mldsa_pk`
/// - ML-DSA-65 signs [`BIND_MLDSA65_TAG`] `|| ed25519_pk || mldsa_pk`
///
/// All binary fields are serialized as unpadded base64url strings.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IdentityBinding {
    /// Format version (must be `1`).
    pub v: u8,
    /// Base64url-nopad 32-byte Ed25519 public key.
    pub ed25519_pk: String,
    /// Base64url-nopad 1,952-byte ML-DSA-65 public key.
    pub mldsa_pk: String,
    /// Base64url-nopad 64-byte Ed25519 signature over `BIND_ED25519_TAG || ed25519_pk || mldsa_pk`.
    pub sig_ed25519: String,
    /// Base64url-nopad 3,309-byte ML-DSA-65 signature over `BIND_MLDSA65_TAG || ed25519_pk || mldsa_pk`.
    pub sig_mldsa: String,
}

impl IdentityBinding {
    /// Create a v1 mutual binding between `ed25519_pk` and `pq_sk`.
    ///
    /// `ed_sign` is invoked once with the complete Ed25519 signing input
    /// (`BIND_ED25519_TAG || ed25519_pk || mldsa_pk`) and must return the 64-byte
    /// Ed25519 signature.
    #[must_use]
    pub fn create(
        ed25519_pk: &[u8; 32],
        ed_sign: impl FnOnce(&[u8]) -> [u8; 64],
        pq_sk: &SigningKey,
    ) -> Self {
        let mldsa_vk = pq_sk.verifying_key();
        let mldsa_pk_bytes = mldsa_vk.to_bytes();

        let mut body = Vec::with_capacity(32 + PK_LEN);
        body.extend_from_slice(ed25519_pk);
        body.extend_from_slice(&mldsa_pk_bytes);

        let mut ed_msg = Vec::with_capacity(BIND_ED25519_TAG.len() + body.len());
        ed_msg.extend_from_slice(BIND_ED25519_TAG);
        ed_msg.extend_from_slice(&body);
        let sig_ed25519 = ed_sign(&ed_msg);

        let sig_mldsa = pq_sk.sign_tagged(BIND_MLDSA65_TAG, &body);

        Self {
            v: 1,
            ed25519_pk: BASE64URL_NOPAD.encode(ed25519_pk),
            mldsa_pk: BASE64URL_NOPAD.encode(&mldsa_pk_bytes),
            sig_ed25519: BASE64URL_NOPAD.encode(&sig_ed25519),
            sig_mldsa: sig_mldsa.to_b64url(),
        }
    }

    /// Verify that this binding matches `expected_ed25519_pk` and that BOTH the
    /// Ed25519 and ML-DSA-65 signatures are valid, returning the bound [`VerifyingKey`].
    ///
    /// `ed_verify` receives `(ed_msg, sig_ed25519)` where `ed_msg` is
    /// `BIND_ED25519_TAG || ed25519_pk || mldsa_pk`, and returns `true` iff the
    /// Ed25519 signature verifies under `expected_ed25519_pk`.
    pub fn verify(
        &self,
        expected_ed25519_pk: &[u8; 32],
        ed_verify: impl FnOnce(&[u8], &[u8; 64]) -> bool,
    ) -> Result<VerifyingKey, PqError> {
        if self.v != 1 {
            return Err(PqError::InvalidEncoding);
        }

        let ed_pk_vec = BASE64URL_NOPAD
            .decode(self.ed25519_pk.as_bytes())
            .map_err(|_| PqError::InvalidEncoding)?;
        let ed_pk: [u8; 32] = ed_pk_vec
            .try_into()
            .map_err(|_| PqError::InvalidPublicKey)?;
        if ed_pk != *expected_ed25519_pk {
            return Err(PqError::VerifyFailed);
        }

        let mldsa_vk = VerifyingKey::from_b64url(&self.mldsa_pk)?;
        let mldsa_pk_bytes = mldsa_vk.to_bytes();

        let sig_ed_vec = BASE64URL_NOPAD
            .decode(self.sig_ed25519.as_bytes())
            .map_err(|_| PqError::InvalidEncoding)?;
        let sig_ed: [u8; 64] = sig_ed_vec
            .try_into()
            .map_err(|_| PqError::InvalidSignature)?;

        let sig_mldsa = Signature::from_b64url(&self.sig_mldsa)?;

        let mut body = Vec::with_capacity(32 + PK_LEN);
        body.extend_from_slice(&ed_pk);
        body.extend_from_slice(&mldsa_pk_bytes);

        let mut ed_msg = Vec::with_capacity(BIND_ED25519_TAG.len() + body.len());
        ed_msg.extend_from_slice(BIND_ED25519_TAG);
        ed_msg.extend_from_slice(&body);
        if !ed_verify(&ed_msg, &sig_ed) {
            return Err(PqError::VerifyFailed);
        }

        mldsa_vk.verify_tagged(BIND_MLDSA65_TAG, &body, &sig_mldsa)?;

        Ok(mldsa_vk)
    }
}

/// Parse a release ML-DSA-65 public key file (such as `crates/update/pubkey_pq.txt`).
///
/// Blank lines, surrounding whitespace, and `#` comments are stripped.
/// - Returns `Ok(None)` when the stripped input is empty (PQ release verification disabled).
/// - Accepts base64url or standard base64 (with or without `=` padding) encoding a
///   1,952-byte [`VerifyingKey`].
/// - Returns `Err(PqError::InvalidEncoding)` or `Err(PqError::InvalidPublicKey)` if
///   non-empty content cannot be decoded into a valid 1,952-byte key.
pub fn parse_release_pubkey(raw: &str) -> Result<Option<VerifyingKey>, PqError> {
    let mut cleaned = String::new();
    for line in raw.lines() {
        let without_comment = line.split('#').next().unwrap_or("");
        let trimmed = without_comment.trim();
        if !trimmed.is_empty() {
            cleaned.push_str(trimmed);
        }
    }

    if cleaned.is_empty() {
        return Ok(None);
    }

    let bytes = decode_b64_flexible(&cleaned)?;
    let vk = VerifyingKey::from_bytes(&bytes)?;
    Ok(Some(vk))
}

/// Construct the canonical ML-DSA-65 signing input for a release artifact.
///
/// Exact byte layout:
///
/// ```text
/// RELEASE_TAG_V1            (27 bytes: b"theuth/release/ml-dsa-65/1\0")
/// || u32-BE(version.len())  (4 bytes)
/// || version.as_bytes()     (version.len() bytes)
/// || u32-BE(filename.len()) (4 bytes)
/// || filename.as_bytes()    (filename.len() bytes)
/// || sha256                 (32 bytes: SHA-256 of the raw release archive)
/// ```
///
/// `filename` is the final path segment of the download URL (for example
/// `theuth-aarch64-apple-darwin.tar.gz`).
///
/// Returns [`PqError::InvalidEncoding`] if `version.len()` or `filename.len()` exceeds
/// `u32::MAX`.
pub fn release_signing_input(
    version: &str,
    filename: &str,
    sha256: &[u8; 32],
) -> Result<Vec<u8>, PqError> {
    let ver_len = u32::try_from(version.len()).map_err(|_| PqError::InvalidEncoding)?;
    let file_len = u32::try_from(filename.len()).map_err(|_| PqError::InvalidEncoding)?;

    let mut out = Vec::with_capacity(
        RELEASE_TAG_V1.len() + 4 + version.len() + 4 + filename.len() + sha256.len(),
    );
    out.extend_from_slice(RELEASE_TAG_V1);
    out.extend_from_slice(&ver_len.to_be_bytes());
    out.extend_from_slice(version.as_bytes());
    out.extend_from_slice(&file_len.to_be_bytes());
    out.extend_from_slice(filename.as_bytes());
    out.extend_from_slice(sha256);
    Ok(out)
}

/// Fallibly sign a release artifact's canonical [`release_signing_input`] with `sk`.
///
/// `filename` must be the final path segment of the release asset URL.
pub fn try_sign_release(
    sk: &SigningKey,
    version: &str,
    filename: &str,
    sha256: &[u8; 32],
) -> Result<Signature, PqError> {
    let input = release_signing_input(version, filename, sha256)?;
    Ok(sk.sign(&input))
}

/// Sign a release artifact's canonical [`release_signing_input`] with `sk`.
///
/// `filename` must be the final path segment of the release asset URL.
#[must_use]
pub fn sign_release(
    sk: &SigningKey,
    version: &str,
    filename: &str,
    sha256: &[u8; 32],
) -> Signature {
    try_sign_release(sk, version, filename, sha256)
        .expect("release version or filename exceeds u32::MAX bytes")
}

/// Optionally verify a release artifact's ML-DSA-65 signature.
///
/// Rules:
/// 1. Parse `pubkey_txt` via [`parse_release_pubkey`]. If it is `Ok(None)` (empty or
///    comment-only), return `Ok(())` immediately regardless of `sig_pq_b64` or
///    `require_when_pubkey_set`.
/// 2. If a public key is configured and `sig_pq_b64` is `Some(s)`, decode and strictly
///    verify the signature over [`release_signing_input`] using the final path segment
///    extracted from `url_or_filename`.
/// 3. If a public key is configured and `sig_pq_b64` is `None`, return
///    `Err(PqError::InvalidSignature)` when `require_when_pubkey_set` is `true`, or
///    `Ok(())` when `false`.
pub fn verify_release_optional(
    pubkey_txt: &str,
    version: &str,
    url_or_filename: &str,
    sha256: &[u8; 32],
    sig_pq_b64: Option<&str>,
    require_when_pubkey_set: bool,
) -> Result<(), PqError> {
    let Some(vk) = parse_release_pubkey(pubkey_txt)? else {
        return Ok(());
    };

    let Some(sig_b64) = sig_pq_b64 else {
        return if require_when_pubkey_set {
            Err(PqError::InvalidSignature)
        } else {
            Ok(())
        };
    };

    let sig = Signature::from_b64url(sig_b64.trim())?;
    let filename = extract_filename(url_or_filename);
    let input = release_signing_input(version, filename, sha256)?;
    vk.verify(&input, &sig)
}

fn decode_b64_flexible(s: &str) -> Result<Vec<u8>, PqError> {
    BASE64URL_NOPAD
        .decode(s.as_bytes())
        .or_else(|_| BASE64URL.decode(s.as_bytes()))
        .or_else(|_| BASE64_NOPAD.decode(s.as_bytes()))
        .or_else(|_| BASE64.decode(s.as_bytes()))
        .map_err(|_| PqError::InvalidEncoding)
}

fn extract_filename(url_or_filename: &str) -> &str {
    let without_fragment = url_or_filename.split('#').next().unwrap_or(url_or_filename);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let trimmed = without_query.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_round_trip_and_sizes() {
        let seed = [0x42u8; SEED_LEN];
        let sk1 = SigningKey::from_seed(&seed);
        assert_eq!(*sk1.to_seed(), seed);

        let vk1 = sk1.verifying_key();
        assert_eq!(vk1.to_bytes().len(), PK_LEN);
        assert_eq!(PK_LEN, 1952);
        assert_eq!(SIG_LEN, 3309);
        assert_eq!(SEED_LEN, 32);

        let sk2 = SigningKey::from_seed(&sk1.to_seed());
        assert_eq!(sk2.verifying_key(), vk1);

        let vk_rt = VerifyingKey::from_bytes(&vk1.to_bytes()).expect("valid pk bytes");
        assert_eq!(vk_rt, vk1);

        let vk_b64_rt = VerifyingKey::from_b64url(&vk1.to_b64url()).expect("valid pk b64url");
        assert_eq!(vk_b64_rt, vk1);

        let sig = sk1.sign(b"hello post-quantum world");
        assert_eq!(sig.to_bytes().len(), SIG_LEN);
        let sig_rt = Signature::from_bytes(&sig.to_bytes()).expect("valid sig bytes");
        assert_eq!(sig_rt, sig);
        let sig_b64_rt = Signature::from_b64url(&sig.to_b64url()).expect("valid sig b64url");
        assert_eq!(sig_b64_rt, sig);

        // Wrong lengths must be rejected strictly.
        assert_eq!(
            VerifyingKey::from_bytes(&[0u8; PK_LEN - 1]),
            Err(PqError::InvalidPublicKey)
        );
        assert_eq!(
            VerifyingKey::from_bytes(&[0u8; PK_LEN + 1]),
            Err(PqError::InvalidPublicKey)
        );
        assert_eq!(
            Signature::from_bytes(&[0u8; SIG_LEN - 1]),
            Err(PqError::InvalidSignature)
        );
        assert_eq!(
            Signature::from_bytes(&[0u8; SIG_LEN + 1]),
            Err(PqError::InvalidSignature)
        );
        // Invalid hint encoding inside a 3,309-byte slice must fail decode.
        assert_eq!(
            Signature::from_bytes(&[0xffu8; SIG_LEN]),
            Err(PqError::InvalidSignature)
        );
    }

    #[test]
    fn generate_produces_working_keypair() {
        let sk = SigningKey::generate();
        let vk = sk.verifying_key();
        let msg = b"generated key message";
        let sig = sk.sign(msg);
        assert_eq!(vk.verify(msg, &sig), Ok(()));
    }

    #[test]
    fn sign_verify_and_tagged_cross_tag_failure() {
        let sk = SigningKey::from_seed(&[0x11u8; SEED_LEN]);
        let vk = sk.verifying_key();

        let msg = b"canonical payload";
        let sig = sk.sign(msg);
        assert_eq!(vk.verify(msg, &sig), Ok(()));
        assert_eq!(
            vk.verify(b"tampered payload", &sig),
            Err(PqError::VerifyFailed)
        );

        // Deterministic signing: same key + message produces identical signature.
        assert_eq!(sk.sign(msg), sig);

        // sign_tagged(tag, body) must equal sign(tag || body).
        let tag_a = b"theuth/test/a/1\0";
        let tag_b = b"theuth/test/b/1\0";
        let body = b"body bytes";
        let sig_tagged = sk.sign_tagged(tag_a, body);
        let mut concat = Vec::new();
        concat.extend_from_slice(tag_a);
        concat.extend_from_slice(body);
        assert_eq!(sig_tagged, sk.sign(&concat));

        assert_eq!(vk.verify_tagged(tag_a, body, &sig_tagged), Ok(()));
        assert_eq!(
            vk.verify_tagged(tag_b, body, &sig_tagged),
            Err(PqError::VerifyFailed)
        );
        assert_eq!(
            vk.verify_tagged(tag_a, b"other body", &sig_tagged),
            Err(PqError::VerifyFailed)
        );
    }

    #[test]
    fn identity_binding_happy_path_and_tamper_cases() {
        let ed_sk = ed25519_dalek::SigningKey::from_bytes(&[0x22u8; 32]);
        let ed_vk = ed_sk.verifying_key();
        let ed_pk_bytes = ed_vk.to_bytes();

        let pq_sk = SigningKey::from_seed(&[0x33u8; SEED_LEN]);
        let pq_vk = pq_sk.verifying_key();

        let binding =
            IdentityBinding::create(&ed_pk_bytes, |msg| ed_sk.sign(msg).to_bytes(), &pq_sk);
        assert_eq!(binding.v, 1);

        let ed_verify = |msg: &[u8], sig_bytes: &[u8; 64]| {
            let sig = ed25519_dalek::Signature::from_bytes(sig_bytes);
            ed_vk.verify(msg, &sig).is_ok()
        };

        // Happy path (including JSON round-trip).
        let json = serde_json::to_string(&binding).expect("serialize binding");
        let parsed: IdentityBinding = serde_json::from_str(&json).expect("deserialize binding");
        assert_eq!(parsed, binding);
        let verified_vk = parsed
            .verify(&ed_pk_bytes, ed_verify)
            .expect("binding should verify");
        assert_eq!(verified_vk, pq_vk);

        // Key mismatch: expected Ed25519 key differs.
        let other_ed_sk = ed25519_dalek::SigningKey::from_bytes(&[0x99u8; 32]);
        let other_ed_pk = other_ed_sk.verifying_key().to_bytes();
        assert_eq!(
            binding.verify(&other_ed_pk, ed_verify),
            Err(PqError::VerifyFailed)
        );

        // Ed25519 signature tamper.
        let mut tampered_ed = binding.clone();
        let mut sig_ed_raw = BASE64URL_NOPAD
            .decode(tampered_ed.sig_ed25519.as_bytes())
            .unwrap();
        sig_ed_raw[0] ^= 0x01;
        tampered_ed.sig_ed25519 = BASE64URL_NOPAD.encode(&sig_ed_raw);
        assert_eq!(
            tampered_ed.verify(&ed_pk_bytes, ed_verify),
            Err(PqError::VerifyFailed)
        );

        // ML-DSA-65 signature tamper (flip a byte in c_tilde so decode still succeeds, verify fails).
        let mut tampered_pq = binding.clone();
        let mut sig_pq_raw = BASE64URL_NOPAD
            .decode(tampered_pq.sig_mldsa.as_bytes())
            .unwrap();
        sig_pq_raw[0] ^= 0x01;
        tampered_pq.sig_mldsa = BASE64URL_NOPAD.encode(&sig_pq_raw);
        assert_eq!(
            tampered_pq.verify(&ed_pk_bytes, ed_verify),
            Err(PqError::VerifyFailed)
        );

        // Unsupported binding version fails closed.
        let mut bad_ver = binding.clone();
        bad_ver.v = 2;
        assert_eq!(
            bad_ver.verify(&ed_pk_bytes, ed_verify),
            Err(PqError::InvalidEncoding)
        );
    }

    #[test]
    fn parse_release_pubkey_empty_comments_and_formats() {
        assert_eq!(parse_release_pubkey(""), Ok(None));
        assert_eq!(parse_release_pubkey("   \n\t  \n"), Ok(None));
        assert_eq!(
            parse_release_pubkey("# unconfigured PQ release key\n# another comment\n"),
            Ok(None)
        );

        let sk = SigningKey::from_seed(&[0x55u8; SEED_LEN]);
        let vk = sk.verifying_key();

        // Unpadded base64url
        assert_eq!(parse_release_pubkey(&vk.to_b64url()), Ok(Some(vk.clone())));

        // Padded base64url with comments and whitespace
        let with_comments = format!(
            "# release key v1\n  {}  # inline comment\n",
            BASE64URL.encode(&vk.to_bytes())
        );
        assert_eq!(parse_release_pubkey(&with_comments), Ok(Some(vk.clone())));

        // Standard base64 (with and without padding)
        assert_eq!(
            parse_release_pubkey(&BASE64.encode(&vk.to_bytes())),
            Ok(Some(vk.clone()))
        );
        assert_eq!(
            parse_release_pubkey(&BASE64_NOPAD.encode(&vk.to_bytes())),
            Ok(Some(vk))
        );

        // Malformed or wrong-length non-empty keys fail closed.
        assert_eq!(
            parse_release_pubkey("not valid base64!!!"),
            Err(PqError::InvalidEncoding)
        );
        assert_eq!(
            parse_release_pubkey(&BASE64URL_NOPAD.encode(&[0u8; 32])),
            Err(PqError::InvalidPublicKey)
        );
    }

    #[test]
    fn release_signing_input_layout_and_verify_release_optional() {
        let sk = SigningKey::from_seed(&[0x77u8; SEED_LEN]);
        let vk = sk.verifying_key();
        let pubkey_txt = format!("# PQ release pubkey\n{}\n", vk.to_b64url());

        let version = "2.40.0";
        let filename = "theuth-aarch64-apple-darwin.tar.gz";
        let url = format!("https://releases.theuth.io/v{version}/{filename}?dl=1#top");
        let sha256: [u8; 32] = Sha256::digest(b"release archive bytes").into();

        // Check exact byte layout: RELEASE_TAG_V1 || u32-BE(ver) || ver || u32-BE(file) || file || sha256.
        let input = release_signing_input(version, filename, &sha256).unwrap();
        let mut expected = Vec::new();
        expected.extend_from_slice(RELEASE_TAG_V1);
        expected.extend_from_slice(&(version.len() as u32).to_be_bytes());
        expected.extend_from_slice(version.as_bytes());
        expected.extend_from_slice(&(filename.len() as u32).to_be_bytes());
        expected.extend_from_slice(filename.as_bytes());
        expected.extend_from_slice(&sha256);
        assert_eq!(input, expected);

        let sig = sign_release(&sk, version, filename, &sha256);
        let sig_b64 = sig.to_b64url();

        // Empty pubkey -> no-op regardless of sig or require flag.
        assert_eq!(
            verify_release_optional("", version, &url, &sha256, None, true),
            Ok(())
        );
        assert_eq!(
            verify_release_optional(
                "# comment only\n",
                version,
                &url,
                &sha256,
                Some("garbage"),
                true
            ),
            Ok(())
        );

        // Pubkey set + valid signature -> Ok (works with full URL or plain filename).
        assert_eq!(
            verify_release_optional(&pubkey_txt, version, &url, &sha256, Some(&sig_b64), true),
            Ok(())
        );
        assert_eq!(
            verify_release_optional(
                &pubkey_txt,
                version,
                filename,
                &sha256,
                Some(&sig_b64),
                true
            ),
            Ok(())
        );

        // Pubkey set + wrong version / filename / digest -> VerifyFailed.
        assert_eq!(
            verify_release_optional(&pubkey_txt, "2.40.1", &url, &sha256, Some(&sig_b64), false),
            Err(PqError::VerifyFailed)
        );
        assert_eq!(
            verify_release_optional(
                &pubkey_txt,
                version,
                "https://releases.theuth.io/v2.40.0/other.tar.gz",
                &sha256,
                Some(&sig_b64),
                false
            ),
            Err(PqError::VerifyFailed)
        );
        let bad_sha = [0x00u8; 32];
        assert_eq!(
            verify_release_optional(&pubkey_txt, version, &url, &bad_sha, Some(&sig_b64), false),
            Err(PqError::VerifyFailed)
        );

        // Pubkey set + missing signature -> Ok when !require, Err when require.
        assert_eq!(
            verify_release_optional(&pubkey_txt, version, &url, &sha256, None, false),
            Ok(())
        );
        assert_eq!(
            verify_release_optional(&pubkey_txt, version, &url, &sha256, None, true),
            Err(PqError::InvalidSignature)
        );
    }

    #[test]
    fn sig_alg_serde_names() {
        assert_eq!(
            serde_json::to_string(&SigAlg::Ed25519).unwrap(),
            "\"ed25519\""
        );
        assert_eq!(
            serde_json::to_string(&SigAlg::MlDsa65).unwrap(),
            "\"ml-dsa-65\""
        );
        assert_eq!(
            serde_json::from_str::<SigAlg>("\"ed25519\"").unwrap(),
            SigAlg::Ed25519
        );
        assert_eq!(
            serde_json::from_str::<SigAlg>("\"ml-dsa-65\"").unwrap(),
            SigAlg::MlDsa65
        );
    }
}
