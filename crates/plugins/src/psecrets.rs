//! Owner: Lane A2 — host-brokered namespace-scoped vault secrets for external plugins (design 255 §3.3).
//!
//! A plugin granted `capabilities: [{ secrets: { prefix: "plugin.<name>." } }]` may call:
//! - `secret/request`: raise a native masked `SecretRequestCard` in the plugin's headless session
//! - `secret/get`: read a secret strictly inside its granted prefix
//! - `secret/set`: encrypt and store a secret strictly inside its granted prefix
//! - `secret/delete`: delete a secret strictly inside its granted prefix
//!
//! Secret values are NEVER logged, and any access outside `grant.prefix` is refused with `-32003`.

use std::collections::HashSet;

use serde_json::Value;

use crate::broker::SessionSlot;
use crate::host::PipeError;
use crate::types::{
    PluginSecretDeleteParams, PluginSecretDeleteResult, PluginSecretGetParams,
    PluginSecretGetResult, PluginSecretRequestParams, PluginSecretRequestResult,
    PluginSecretSetParams, PluginSecretSetResult, PluginSecretStored, SecretsGrant,
};

/// Plugin → host JSON-RPC method names (design 255 §3.3).
pub const METHOD_SECRET_REQUEST: &str = "secret/request";
/// Plugin → host JSON-RPC method name for reading one scoped secret.
pub const METHOD_SECRET_GET: &str = "secret/get";
/// Plugin → host JSON-RPC method name for storing one scoped secret.
pub const METHOD_SECRET_SET: &str = "secret/set";
/// Plugin → host JSON-RPC method name for deleting one scoped secret.
pub const METHOD_SECRET_DELETE: &str = "secret/delete";

fn vault_unavailable() -> PipeError {
    PipeError {
        code: -32000,
        message: "the secrets vault is not available".into(),
        data: None,
    }
}

fn internal_err(message: impl Into<String>) -> PipeError {
    PipeError {
        code: -32000,
        message: message.into(),
        data: None,
    }
}

fn lookup_secrets() -> Result<kameo::actor::ActorRef<secrets::SecretsActor>, PipeError> {
    kameo::actor::ActorRef::<secrets::SecretsActor>::lookup(secrets::SECRETS_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(vault_unavailable)
}

/// Verify that `name` is a valid vault secret name AND lies strictly within `grant.prefix`.
pub(crate) fn check_name(name: &str, grant: &SecretsGrant) -> Result<(), PipeError> {
    if !secrets::vault::valid_name(name) {
        return Err(PipeError::params(
            "/name",
            "name must match [A-Za-z0-9_.-]{1,64}",
        ));
    }
    if name.strip_prefix(&grant.prefix).is_none_or(str::is_empty) {
        return Err(PipeError::not_granted("secret", name));
    }
    Ok(())
}

/// Handle `secret/request`: raise a `secrets::Request` on `SECRETS_ACTOR` using the plugin's
/// headless session, wait for user answer/decline/timeout, and return [`PluginSecretRequestResult`].
pub(crate) async fn request(
    slot: SessionSlot,
    plugin: String,
    grant: SecretsGrant,
    params: Value,
) -> Result<Value, PipeError> {
    let p: PluginSecretRequestParams =
        serde_json::from_value(params).map_err(|e| PipeError::params("/", e.to_string()))?;
    if p.title.trim().is_empty() {
        return Err(PipeError::params("/title", "`title` is required"));
    }
    if p.fields.is_empty() || p.fields.len() > 16 {
        return Err(PipeError::params(
            "/fields",
            "fields must have 1 to 16 entries",
        ));
    }
    {
        let mut seen = HashSet::with_capacity(p.fields.len());
        for (i, f) in p.fields.iter().enumerate() {
            check_name(&f.name, &grant)?;
            if !seen.insert(f.name.as_str()) {
                return Err(PipeError::params(
                    &format!("/fields/{i}/name"),
                    format!("duplicate secret name `{}`", f.name),
                ));
            }
        }
    }
    let expires = p
        .expires
        .as_deref()
        .map(|e| {
            secrets::expiry::normalize(e, crate::actor::now_ms())
                .map_err(|err| PipeError::params("/expires", err))
        })
        .transpose()?;

    let session = crate::broker::headless(&slot, &plugin, tools::Risk::ReadOnly).await?;
    let actor = lookup_secrets()?;
    let fields = p
        .fields
        .into_iter()
        .map(|f| secrets::SecretRequestField {
            name: f.name,
            label: f.label,
            masked: f.masked,
            current: None,
            note: f.note,
        })
        .collect();
    let req = secrets::Request {
        session,
        title: Some(p.title),
        fields,
        id: None,
        expires,
    };
    let out = actor.ask(req).await.map_err(|e| match e {
        kameo::error::SendError::HandlerError(msg) => internal_err(msg),
        other => internal_err(other.to_string()),
    })?;
    let status = if !out.stored.is_empty() {
        "stored"
    } else if out.waived {
        "waived"
    } else if out.timed_out {
        "timed_out"
    } else {
        "declined"
    };
    let result = PluginSecretRequestResult {
        status: status.to_owned(),
        stored: out
            .stored
            .into_iter()
            .map(|(name, version)| PluginSecretStored { name, version })
            .collect(),
        expires_ms: out.expires_ms,
    };
    serde_json::to_value(result).map_err(|e| internal_err(e.to_string()))
}

/// Handle `secret/get`: read one secret under `grant.prefix` from `secrets::handle(&rt)`.
pub(crate) async fn get(
    rt: runtime::Runtime,
    grant: SecretsGrant,
    params: Value,
) -> Result<Value, PipeError> {
    let p: PluginSecretGetParams =
        serde_json::from_value(params).map_err(|e| PipeError::params("/", e.to_string()))?;
    check_name(&p.name, &grant)?;
    let Some(vault) = secrets::handle(&rt).await else {
        return Err(vault_unavailable());
    };
    let result = match vault.get_versioned(&p.name) {
        Some((version, val)) => PluginSecretGetResult {
            exists: true,
            value: Some(val.as_str().to_owned()),
            version: Some(version),
        },
        None => PluginSecretGetResult {
            exists: false,
            value: None,
            version: None,
        },
    };
    serde_json::to_value(result).map_err(|e| internal_err(e.to_string()))
}

/// Handle `secret/set`: encrypt and store one secret under `grant.prefix` via `SECRETS_ACTOR`.
pub(crate) async fn set(
    plugin: String,
    grant: SecretsGrant,
    params: Value,
) -> Result<Value, PipeError> {
    let p: PluginSecretSetParams =
        serde_json::from_value(params).map_err(|e| PipeError::params("/", e.to_string()))?;
    check_name(&p.name, &grant)?;
    let actor = lookup_secrets()?;
    let info = actor
        .ask(secrets::Set {
            name: p.name,
            value: p.value,
            note: p.note,
            source: format!("plugin:{plugin}"),
        })
        .await
        .map_err(|e| match e {
            kameo::error::SendError::HandlerError(msg) => internal_err(msg),
            other => internal_err(other.to_string()),
        })?;
    let result = PluginSecretSetResult {
        name: info.name,
        version: info.current,
    };
    serde_json::to_value(result).map_err(|e| internal_err(e.to_string()))
}

/// Handle `secret/delete`: delete one secret under `grant.prefix` via `SECRETS_ACTOR`.
pub(crate) async fn delete(grant: SecretsGrant, params: Value) -> Result<Value, PipeError> {
    let p: PluginSecretDeleteParams =
        serde_json::from_value(params).map_err(|e| PipeError::params("/", e.to_string()))?;
    check_name(&p.name, &grant)?;
    let actor = lookup_secrets()?;
    let deleted = match actor.ask(secrets::Delete { name: p.name }).await {
        Ok(()) => true,
        Err(kameo::error::SendError::HandlerError(msg))
            if msg.contains("unknown") || msg.contains("not found") =>
        {
            false
        }
        Err(kameo::error::SendError::HandlerError(msg)) => return Err(internal_err(msg)),
        Err(other) => return Err(internal_err(other.to_string())),
    };
    serde_json::to_value(PluginSecretDeleteResult { deleted })
        .map_err(|e| internal_err(e.to_string()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use kameo::actor::Spawn as _;
    use serde_json::json;

    use super::*;

    fn demo_grant() -> SecretsGrant {
        SecretsGrant {
            prefix: "plugin.demo.".into(),
        }
    }

    #[test]
    fn check_name_enforces_prefix_and_vault_syntax() {
        let grant = demo_grant();
        assert!(check_name("plugin.demo.token", &grant).is_ok());
        assert!(check_name("plugin.demo.state.bundle", &grant).is_ok());

        let err = check_name("plugin.other.token", &grant).unwrap_err();
        assert_eq!(err.code, -32003);

        let err = check_name("openai.api_key", &grant).unwrap_err();
        assert_eq!(err.code, -32003);

        let err = check_name("plugin.demo.bad/slash", &grant).unwrap_err();
        assert_eq!(err.code, -32602);
        assert_eq!(err.message, "name must match [A-Za-z0-9_.-]{1,64}");

        let err = check_name("plugin.demo.", &grant).unwrap_err();
        assert_eq!(err.code, -32003);

        let err = check_name("", &grant).unwrap_err();
        assert_eq!(err.code, -32602);
    }

    #[tokio::test]
    async fn get_set_delete_round_trip_in_temp_vault() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(Default::default(), dir.path().to_path_buf());
        let vault = Arc::new(
            secrets::Vault::open(dir.path(), secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let actor = secrets::SecretsActor::spawn(secrets::SecretsActor::new(
            vault,
            rt.clone(),
            Duration::from_secs(5),
        ));
        actor.register(secrets::SECRETS_ACTOR).unwrap();

        let grant = demo_grant();

        let missing: PluginSecretGetResult = serde_json::from_value(
            get(
                rt.clone(),
                grant.clone(),
                json!({ "name": "plugin.demo.token" }),
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert!(!missing.exists);
        assert_eq!(missing.value, None);
        assert_eq!(missing.version, None);

        let stored: PluginSecretSetResult = serde_json::from_value(
            set(
                "demo".into(),
                grant.clone(),
                json!({
                    "name": "plugin.demo.token",
                    "value": "s3cr3t-value",
                    "note": "demo token"
                }),
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(stored.name, "plugin.demo.token");
        assert_eq!(stored.version, 1);

        let got: PluginSecretGetResult = serde_json::from_value(
            get(
                rt.clone(),
                grant.clone(),
                json!({ "name": "plugin.demo.token" }),
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert!(got.exists);
        assert_eq!(got.value.as_deref(), Some("s3cr3t-value"));
        assert_eq!(got.version, Some(1));

        let deleted_first: PluginSecretDeleteResult = serde_json::from_value(
            delete(grant.clone(), json!({ "name": "plugin.demo.token" }))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(deleted_first.deleted);

        let after: PluginSecretGetResult = serde_json::from_value(
            get(rt, grant.clone(), json!({ "name": "plugin.demo.token" }))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(!after.exists);
        assert_eq!(after.value, None);
        assert_eq!(after.version, None);

        let deleted_again: PluginSecretDeleteResult = serde_json::from_value(
            delete(grant, json!({ "name": "plugin.demo.token" }))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(!deleted_again.deleted);
    }

    #[tokio::test]
    async fn request_rejects_out_of_prefix_field_before_touching_actor() {
        let slot: SessionSlot = Arc::default();
        let grant = demo_grant();

        let err = request(
            slot.clone(),
            "demo".into(),
            grant.clone(),
            json!({
                "title": "Configure demo",
                "fields": [
                    { "name": "plugin.demo.ok", "label": "OK" },
                    { "name": "openai.api_key", "label": "Out of scope" }
                ]
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, -32003);
        assert_eq!(err.data, Some(json!({ "secret": "openai.api_key" })));

        let err = request(
            slot.clone(),
            "demo".into(),
            grant.clone(),
            json!({
                "title": "   ",
                "fields": [{ "name": "plugin.demo.ok", "label": "OK" }]
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, -32602);
        assert_eq!(err.message, "`title` is required");

        let err = request(
            slot,
            "demo".into(),
            grant,
            json!({
                "title": "Configure demo",
                "fields": []
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, -32602);
        assert_eq!(err.message, "fields must have 1 to 16 entries");
    }
}
