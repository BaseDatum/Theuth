//! Endpoint approval grants authenticated with HMAC-SHA256 under an engine-local vault key
//! `events/grants-key` (design doc 231 §2; same MAC pattern as `crates/plugins/src/grants.rs`).

use hmac::{Hmac, KeyInit as _, Mac as _};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

/// Engine-local vault `meta` key holding the 32-byte MAC key for webhook endpoint grants.
pub const GRANTS_KEY_NAME: &str = "events/grants-key";

/// One approved endpoint row stored in `webhooks.sqlite` `grants`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    /// Endpoint name (`<name>.yaml` file stem).
    pub name: String,
    /// Lowercase hex SHA-256 of the approved YAML file bytes.
    pub sha256: String,
    /// RFC 3339 timestamp of the owner press.
    pub approved_at: String,
    /// Pressing client label (e.g. `"desktop"`, `"ios"`).
    pub approved_via: String,
    /// Lowercase hex HMAC-SHA256 over the canonical JSON of `(name, sha256, approved_at, approved_via)`.
    pub mac: String,
}

#[derive(Serialize)]
struct Signed<'a> {
    name: &'a str,
    sha256: &'a str,
    approved_at: &'a str,
    approved_via: &'a str,
}

fn canonical(
    name: &str,
    sha256: &str,
    approved_at: &str,
    approved_via: &str,
) -> anyhow::Result<Vec<u8>> {
    let signed = Signed {
        name,
        sha256,
        approved_at,
        approved_via,
    };
    let val = serde_json::to_value(&signed)?;
    Ok(serde_json::to_vec(&val)?)
}

fn mac_for(
    key: &[u8; 32],
    name: &str,
    sha256: &str,
    approved_at: &str,
    approved_via: &str,
) -> anyhow::Result<HmacSha256> {
    let mut mac = HmacSha256::new_from_slice(key)?;
    mac.update(&canonical(name, sha256, approved_at, approved_via)?);
    Ok(mac)
}

/// Load or create the 32-byte engine-local MAC key `events/grants-key` in `vault`.
///
/// Stored via [`secrets::Vault::local_secret`] / [`secrets::Vault::set_local_secret`], so it is
/// sealed under this engine's own key and never replicates across the mesh.
pub async fn load_or_create_key(vault: &secrets::Vault) -> anyhow::Result<Zeroizing<[u8; 32]>> {
    if let Some(bytes) = vault.local_secret(GRANTS_KEY_NAME).await? {
        let arr: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
            anyhow::anyhow!(
                "{GRANTS_KEY_NAME}: expected 32 bytes, got {}",
                bytes.len()
            )
        })?;
        return Ok(Zeroizing::new(arr));
    }
    let fresh = Zeroizing::new(rand::random::<[u8; 32]>());
    vault.set_local_secret(GRANTS_KEY_NAME, &*fresh).await?;
    Ok(fresh)
}

/// Create a signed [`Grant`] for `(name, sha256, approved_at, approved_via)` under `key`.
pub fn sign_grant(
    key: &[u8; 32],
    name: &str,
    sha256: &str,
    approved_at: &str,
    approved_via: &str,
) -> anyhow::Result<Grant> {
    let mac = hex::encode(
        mac_for(key, name, sha256, approved_at, approved_via)?
            .finalize()
            .into_bytes(),
    );
    Ok(Grant {
        name: name.to_owned(),
        sha256: sha256.to_owned(),
        approved_at: approved_at.to_owned(),
        approved_via: approved_via.to_owned(),
        mac,
    })
}

/// Constant-time check that `grant` carries a valid MAC under `key` and matches `(expected_name, expected_sha256)`.
pub fn verify_grant(
    key: &[u8; 32],
    grant: &Grant,
    expected_name: &str,
    expected_sha256: &str,
) -> bool {
    if grant.name != expected_name || grant.sha256 != expected_sha256 {
        return false;
    }
    let Ok(want) = hex::decode(&grant.mac) else {
        return false;
    };
    mac_for(
        key,
        &grant.name,
        &grant.sha256,
        &grant.approved_at,
        &grant.approved_via,
    )
    .is_ok_and(|m| m.verify_slice(&want).is_ok())
}
