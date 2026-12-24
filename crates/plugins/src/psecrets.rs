//! Owner: Lane A2 — host-brokered namespace-scoped vault secrets for external plugins (design 255 §3.3).
//!
//! A plugin granted `capabilities: [{ secrets: { prefix: "plugin.<name>." } }]` may call:
//! - `secret/request`: raise a native masked `SecretRequestCard` in the plugin's headless session
//! - `secret/get`: read a secret strictly inside its granted prefix
//! - `secret/set`: encrypt and store a secret strictly inside its granted prefix
//! - `secret/delete`: delete a secret strictly inside its granted prefix
//!
//! Secret values are NEVER logged, and any access outside `grant.prefix` is refused with `-32003`.

use serde_json::Value;

use crate::broker::SessionSlot;
use crate::host::PipeError;
use crate::types::SecretsGrant;

/// Plugin → host JSON-RPC method names (design 255 §3.3).
pub const METHOD_SECRET_REQUEST: &str = "secret/request";
pub const METHOD_SECRET_GET: &str = "secret/get";
pub const METHOD_SECRET_SET: &str = "secret/set";
pub const METHOD_SECRET_DELETE: &str = "secret/delete";

/// Verify that `name` is a valid vault secret name AND lies strictly within `grant.prefix`.
pub(crate) fn check_name(name: &str, grant: &SecretsGrant) -> Result<(), PipeError> {
    let _ = (name, grant);
    todo!("Lane A2: validate secrets::vault::valid_name(name) and name.starts_with(&grant.prefix)")
}

/// Handle `secret/request`: raise a `secrets::Request` on `SECRETS_ACTOR` using the plugin's
/// headless session, wait for user answer/decline/timeout, and return [`PluginSecretRequestResult`].
pub(crate) async fn request(
    slot: SessionSlot,
    plugin: String,
    grant: SecretsGrant,
    params: Value,
) -> Result<Value, PipeError> {
    let _ = (slot, plugin, grant, params);
    todo!("Lane A2: parse PluginSecretRequestParams, check all field names, ask SECRETS_ACTOR")
}

/// Handle `secret/get`: read one secret under `grant.prefix` from `secrets::handle(&rt)`.
pub(crate) async fn get(
    rt: runtime::Runtime,
    grant: SecretsGrant,
    params: Value,
) -> Result<Value, PipeError> {
    let _ = (rt, grant, params);
    todo!("Lane A2: parse PluginSecretGetParams, check_name, read vault.get_versioned")
}

/// Handle `secret/set`: encrypt and store one secret under `grant.prefix` via `SECRETS_ACTOR`.
pub(crate) async fn set(
    plugin: String,
    grant: SecretsGrant,
    params: Value,
) -> Result<Value, PipeError> {
    let _ = (plugin, grant, params);
    todo!("Lane A2: parse PluginSecretSetParams, check_name, ask SECRETS_ACTOR Set")
}

/// Handle `secret/delete`: delete one secret under `grant.prefix` via `SECRETS_ACTOR`.
pub(crate) async fn delete(grant: SecretsGrant, params: Value) -> Result<Value, PipeError> {
    let _ = (grant, params);
    todo!("Lane A2: parse PluginSecretDeleteParams, check_name, ask SECRETS_ACTOR Delete")
}
