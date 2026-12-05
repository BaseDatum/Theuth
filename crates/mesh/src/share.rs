//! 210 §5.7 (D21, D22): the mesh's side of public web sharing. The mesh share key
//! (`mesh/share_key`) behind a signing handle, the lease-holder predicate that alone may mint
//! it, who may receive a delegation, and removal events. Generic: no `share-proto`; the share
//! plugin builds and signs its records through [`ShareKey`]. [`crate::net::Net::dial_alpn`] is
//! the transport half (D18).

#[cfg(target_os = "ios")]
use crate::identity::{PublicKey, SecretKey, Signature};
#[cfg(not(target_os = "ios"))]
use iroh::{PublicKey, SecretKey, Signature};
use secrets::Vault;
use tokio::sync::broadcast;
use zeroize::Zeroizing;

use crate::types::EngineId;

/// The mesh share key, loaded from the vault: an Ed25519 secret (`mesh/share_key`) whose public
/// half is the mesh id at every share edge, paired with its optional ML-DSA-65 sibling
/// (`mesh/share_key_mldsa`, design 241 §3.2). The bytes never leave this handle except inside
/// [`ShareKey::with_secret`] / [`ShareKey::with_pq_secret`]'s borrow; `Debug` shows public
/// metadata only.
pub struct ShareKey {
    secret: SecretKey,
    version: u32,
    pq: Option<pqsig::SigningKey>,
    pq_version: Option<u32>,
}

impl ShareKey {
    fn from_rows(
        (version, bytes): (u32, Zeroizing<[u8; 32]>),
        pq: Option<(u32, Zeroizing<[u8; 32]>)>,
    ) -> Self {
        let (pq_version, pq) = match pq {
            Some((v, seed)) => (Some(v), Some(pqsig::SigningKey::from_seed(&seed))),
            None => (None, None),
        };
        Self {
            secret: SecretKey::from_bytes(&bytes),
            version,
            pq,
            pq_version,
        }
    }

    /// The mesh id: the key's public half.
    pub fn mesh_id(&self) -> PublicKey {
        self.secret.public()
    }

    /// The `mesh/share_key` row version this key was read at (the rekey's compare-and-set
    /// precondition, [`Vault::replace_mesh_share_key`]).
    pub fn version(&self) -> u32 {
        self.version
    }

    /// The ML-DSA-65 public key when `mesh/share_key_mldsa` is present (design 241 §3.2).
    pub fn pq_public(&self) -> Option<pqsig::VerifyingKey> {
        self.pq.as_ref().map(pqsig::SigningKey::verifying_key)
    }

    /// The `mesh/share_key_mldsa` row version when present.
    pub fn pq_version(&self) -> Option<u32> {
        self.pq_version
    }

    /// Ed25519 over `msg` (the caller prepends its record's domain tag).
    pub fn sign(&self, msg: &[u8]) -> Signature {
        self.secret.sign(msg)
    }

    /// ML-DSA-65 over `tag ‖ body` when the PQ sibling key is loaded.
    pub fn sign_pq(&self, tag: &[u8], body: &[u8]) -> Option<pqsig::Signature> {
        self.pq.as_ref().map(|sk| sk.sign_tagged(tag, body))
    }

    /// Run `f` with the secret borrowed, for signers that take a `&SecretKey`
    /// (`share_proto::Delegation::sign`, `Rekey::sign`). `f` must not keep or copy it.
    pub fn with_secret<R>(&self, f: impl FnOnce(&SecretKey) -> R) -> R {
        f(&self.secret)
    }

    /// Run `f` with the ML-DSA-65 signing key borrowed, if present. `f` must not keep or copy it.
    pub fn with_pq_secret<R>(&self, f: impl FnOnce(&pqsig::SigningKey) -> R) -> Option<R> {
        self.pq.as_ref().map(f)
    }
}

impl std::fmt::Debug for ShareKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShareKey")
            .field("mesh_id", &self.mesh_id())
            .field("version", &self.version)
            .field("has_pq", &self.pq.is_some())
            .field("pq_version", &self.pq_version)
            .finish_non_exhaustive()
    }
}

/// This engine is the synced lease holder: the hub flag, the first sync done, and the mesh
/// actor's lease naming this engine (the predicate of `crates/link/src/rpc_support.rs`, since
/// `is_hub()` alone is true on both sides of a dual-hub window). A lone engine holds its own
/// lease; without a running mesh actor this is `false`.
pub async fn is_lease_holder() -> bool {
    if !(crate::is_hub() && crate::synced()) {
        return false;
    }
    let Some(mesh) = crate::actor() else {
        return false;
    };
    mesh.ask(crate::Lease)
        .await
        .is_ok_and(|s| s.lease.holder.as_ref() == Some(&s.self_id))
}

/// The mesh share key when the row exists (any engine of the mesh); `Ok(None)` = not minted.
pub fn share_key(vault: &Vault) -> anyhow::Result<Option<ShareKey>> {
    let Some(ed) = vault.mesh_share_key_if_set()? else {
        return Ok(None);
    };
    let pq = vault.mesh_share_key_pq_if_set()?;
    Ok(Some(ShareKey::from_rows(ed, pq)))
}

/// The mesh share key, minted when missing only by the synced lease holder
/// ([`is_lease_holder`]), with `set_if_version(…, None)` and a read-back. Any other engine
/// without the row gets an error and writes nothing. When the lease holder sees an existing
/// `mesh/share_key` without `mesh/share_key_mldsa`, it also mints the ML-DSA-65 sibling
/// (design 241 §3.2).
// TODO(210-M2): the settle rule (`crate::wait_synced`, then `rekey_settle_secs`, then a
// re-read) for the dual-holder window; M1 is one engine as its own holder.
pub async fn ensure_share_key(vault: &Vault) -> anyhow::Result<ShareKey> {
    if let Some(ed) = vault.mesh_share_key_if_set()? {
        let pq = match vault.mesh_share_key_pq_if_set()? {
            Some(pq) => Some(pq),
            None if is_lease_holder().await => Some(vault.mesh_share_key_pq(true).await?),
            None => None,
        };
        return Ok(ShareKey::from_rows(ed, pq));
    }
    let holder = is_lease_holder().await;
    let ed = vault.mesh_share_key(holder).await?;
    let pq = Some(vault.mesh_share_key_pq(holder).await?);
    Ok(ShareKey::from_rows(ed, pq))
}

/// 210 §5.7 (F-M1): the holder signs a delegation only for itself or a live peer (paired:
/// neither tombstoned nor quarantined). `false` before the mesh bound its endpoint, except for
/// this engine's own id once it is known.
pub fn may_delegate(engine: &str) -> bool {
    crate::self_id().as_deref() == Some(engine) || crate::is_paired(engine) == Some(true)
}

/// 210 §5.7 (D22): tombstoned engines as they leave the paired set, the rekey trigger
/// ([`crate::net::Net::subscribe_removals`]); `None` before the mesh bound its endpoint.
// TODO(210-M2): the share plugin's rekey state machine subscribes and reconciles with
// [`crate::RemovedPeers`] on start and on lease gain.
pub fn subscribe_removals() -> Option<broadcast::Receiver<EngineId>> {
    crate::net().map(|n| n.subscribe_removals())
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use super::*;

    /// Without a running mesh actor no engine is the lease holder, so nothing mints; once the
    /// row exists (minted by a holder) any engine loads it, and the handle signs under the
    /// mesh id.
    #[tokio::test]
    async fn only_the_holder_mints_and_the_handle_signs() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path(), secrets::KeyStore::File)
            .await
            .unwrap();
        assert!(!is_lease_holder().await);
        assert!(ensure_share_key(&vault).await.is_err());
        assert!(share_key(&vault).unwrap().is_none(), "nothing written");

        vault.mesh_share_key(true).await.unwrap();
        let key = ensure_share_key(&vault).await.unwrap();
        assert_eq!(key.version(), 1);
        assert!(key.pq_public().is_none(), "no PQ row yet");
        assert_eq!(share_key(&vault).unwrap().unwrap().mesh_id(), key.mesh_id());
        let sig = key.sign(b"tag\0body");
        assert!(key.mesh_id().verify(b"tag\0body", &sig).is_ok());

        // Once the ML-DSA-65 sibling is minted, ShareKey loads and signs with both keys.
        vault.mesh_share_key_pq(true).await.unwrap();
        let key = ensure_share_key(&vault).await.unwrap();
        assert_eq!(key.pq_version(), Some(1));
        let pq_pk = key.pq_public().expect("PQ verifying key");
        let pq_sig = key.sign_pq(b"tag\0", b"body").expect("PQ signature");
        assert!(pq_pk.verify_tagged(b"tag\0", b"body", &pq_sig).is_ok());
    }
}
