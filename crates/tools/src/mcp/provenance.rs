//! Generation provenance sidecars (`<file>.provenance.json`) shared by MCP
//! result materialization and `download_file`.
//!
//! Never persists raw presigned query strings, fragments, or URL credentials:
//! `source_host` is always stripped to host (plus optional port) only.

use std::path::{Path, PathBuf};

use chrono::Utc;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::secrets;

/// Structured provenance metadata written beside a generated or downloaded
/// media file at `<file>.provenance.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Provenance {
    /// Upstream provider name (e.g. `"higgsfield"`, `"fal"`, `"runway"`, `"elevenlabs"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// MCP server name that produced the asset, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// Tool name that produced the asset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Model identifier used for generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Prompt text used for generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Generation parameters (aspect ratio, duration, resolution, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    /// Random seed (integer or string).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<Value>,
    /// Upstream provider request or job id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Cost object or numeric cost reported by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<Value>,
    /// Hostname (and optional non-default port) the asset was fetched from;
    /// query strings, paths, and userinfo are always stripped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_host: Option<String>,
    /// Input asset references (paths, artifact call ids, or prior revisions).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
    /// RFC-3339 creation timestamp (UTC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

/// Sidecar path `<file>.provenance.json` next to `file`.
#[must_use]
pub fn sidecar_path(file: &Path) -> PathBuf {
    let mut s = file.as_os_str().to_owned();
    s.push(".provenance.json");
    PathBuf::from(s)
}

/// Extract host (and optional explicit port) from a URL or bare host string,
/// stripping userinfo, path, query string, and fragment so signed URL tokens
/// can never leak into provenance sidecars.
#[must_use]
pub fn host_of_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(u) = reqwest::Url::parse(trimmed) {
        return u
            .host_str()
            .filter(|h| !h.is_empty())
            .map(|host| match u.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            });
    }
    // Fallback for bare host or host/path?query without scheme.
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host_port = host_port.trim();
    (!host_port.is_empty()).then(|| host_port.to_owned())
}

fn redact_value(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(secrets::redact(s).into_owned()),
        Value::Array(arr) => Value::Array(arr.iter().map(redact_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redact_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

impl Provenance {
    /// `true` when at least one substantive field (besides `created_at`) is set.
    #[must_use]
    pub fn has_metadata(&self) -> bool {
        self.provider.is_some()
            || self.server.is_some()
            || self.tool.is_some()
            || self.model.is_some()
            || self.prompt.is_some()
            || self.params.is_some()
            || self.seed.is_some()
            || self.request_id.is_some()
            || self.cost.is_some()
            || self.source_host.is_some()
            || !self.inputs.is_empty()
    }

    /// Build provenance from an MCP tool invocation and optional source URL.
    #[must_use]
    pub fn from_mcp_call(
        server: &str,
        tool: &str,
        args: &Map<String, Value>,
        source_url: Option<&str>,
    ) -> Self {
        let str_field = |k: &str| {
            args.get(k)
                .and_then(Value::as_str)
                .map(|s| secrets::redact(s).into_owned())
        };
        let inputs = args
            .get("inputs")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| secrets::redact(s).into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let params = if args.is_empty() {
            None
        } else {
            let mut rest = Map::new();
            for (k, v) in args {
                if matches!(
                    k.as_str(),
                    "provider" | "model" | "prompt" | "seed" | "request_id" | "cost" | "inputs"
                ) {
                    continue;
                }
                rest.insert(k.clone(), redact_value(v));
            }
            (!rest.is_empty()).then_some(Value::Object(rest))
        };
        Self {
            provider: str_field("provider"),
            server: Some(server.to_owned()),
            tool: Some(tool.to_owned()),
            model: str_field("model"),
            prompt: str_field("prompt"),
            params,
            seed: args.get("seed").map(redact_value),
            request_id: str_field("request_id"),
            cost: args.get("cost").map(redact_value),
            source_host: source_url.and_then(host_of_url),
            inputs,
            created_at: Some(Utc::now().to_rfc3339()),
        }
    }

    /// Fill any missing top-level generation metadata (`provider`, `model`,
    /// `seed`, `request_id`, `cost`) from an MCP tool's `structuredContent`
    /// object, redacting secrets. Existing fields on `self` are preserved.
    pub fn enrich_from_structured(&mut self, structured: Option<&Value>) {
        let Some(obj) = structured.and_then(Value::as_object) else {
            return;
        };
        let str_field = |k: &str| {
            obj.get(k)
                .and_then(Value::as_str)
                .map(|s| secrets::redact(s).into_owned())
        };
        if self.provider.is_none() {
            self.provider = str_field("provider");
        }
        if self.model.is_none() {
            self.model = str_field("model");
        }
        if self.seed.is_none() {
            self.seed = obj.get("seed").map(redact_value);
        }
        if self.request_id.is_none() {
            self.request_id = str_field("request_id").or_else(|| str_field("requestId"));
        }
        if self.cost.is_none() {
            self.cost = obj.get("cost").map(redact_value);
        }
    }

    /// Merge `override_prov` (e.g. caller-supplied metadata) over `self`,
    /// preferring explicit values in `override_prov` while preserving fallback
    /// values from `self` (such as `source_host`).
    #[must_use]
    pub fn merge(self, override_prov: Self) -> Self {
        Self {
            provider: override_prov.provider.or(self.provider),
            server: override_prov.server.or(self.server),
            tool: override_prov.tool.or(self.tool),
            model: override_prov.model.or(self.model),
            prompt: override_prov.prompt.or(self.prompt),
            params: override_prov.params.or(self.params),
            seed: override_prov.seed.or(self.seed),
            request_id: override_prov.request_id.or(self.request_id),
            cost: override_prov.cost.or(self.cost),
            source_host: override_prov.source_host.or(self.source_host),
            inputs: if override_prov.inputs.is_empty() {
                self.inputs
            } else {
                override_prov.inputs
            },
            created_at: override_prov.created_at.or(self.created_at),
        }
    }

    /// Return a sanitized copy safe to persist on disk: `source_host` stripped
    /// to host[:port], secrets scrubbed, and `created_at` filled if absent.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        Self {
            provider: self
                .provider
                .as_deref()
                .map(|s| secrets::redact(s).into_owned()),
            server: self
                .server
                .as_deref()
                .map(|s| secrets::redact(s).into_owned()),
            tool: self
                .tool
                .as_deref()
                .map(|s| secrets::redact(s).into_owned()),
            model: self
                .model
                .as_deref()
                .map(|s| secrets::redact(s).into_owned()),
            prompt: self
                .prompt
                .as_deref()
                .map(|s| secrets::redact(s).into_owned()),
            params: self.params.as_ref().map(redact_value),
            seed: self.seed.as_ref().map(redact_value),
            request_id: self
                .request_id
                .as_deref()
                .map(|s| secrets::redact(s).into_owned()),
            cost: self.cost.as_ref().map(redact_value),
            source_host: self.source_host.as_deref().and_then(host_of_url),
            inputs: self
                .inputs
                .iter()
                .map(|s| secrets::redact(s).into_owned())
                .collect(),
            created_at: Some(
                self.created_at
                    .clone()
                    .unwrap_or_else(|| Utc::now().to_rfc3339()),
            ),
        }
    }
}

/// Atomically write `<file>.provenance.json` next to `file`.
pub fn write_sidecar(file: &Path, prov: &Provenance) -> anyhow::Result<PathBuf> {
    let path = sidecar_path(file);
    let clean = prov.sanitized();
    let json = serde_json::to_vec_pretty(&clean)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    platform::files::write_atomic(&path, &json)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_of_url_strips_query_path_userinfo_and_fragment() {
        assert_eq!(
            host_of_url(
                "https://user:pass@cdn.higgsfield.ai/out/v1.mp4?X-Amz-Signature=secret#frag"
            ),
            Some("cdn.higgsfield.ai".into())
        );
        assert_eq!(
            host_of_url("http://127.0.0.1:8188/view?filename=x.png&token=abc"),
            Some("127.0.0.1:8188".into())
        );
        assert_eq!(
            host_of_url("cdn.example.com/path?sig=123"),
            Some("cdn.example.com".into())
        );
        assert_eq!(host_of_url("file:///tmp/out.mp4"), None);
        assert_eq!(host_of_url("data:image/png;base64,AAAA"), None);
        assert_eq!(host_of_url("   "), None);
    }

    #[test]
    fn write_sidecar_creates_expected_json_beside_file() {
        let _secrets = secrets::test_secrets_read();
        let dir = crate::test_dir("prov");
        let media = dir.path().join("clip.mp4");
        std::fs::write(&media, b"fake").unwrap();

        let mut args = Map::new();
        args.insert("model".into(), Value::String("kling-v3".into()));
        args.insert("prompt".into(), Value::String("neon rain".into()));
        args.insert("seed".into(), Value::from(42));
        args.insert("duration".into(), Value::from(5));

        let prov = Provenance::from_mcp_call(
            "higgsfield",
            "generate_video",
            &args,
            Some("https://cdn.higgsfield.ai/r/1.mp4?token=signed-secret"),
        );
        let sidecar = write_sidecar(&media, &prov).unwrap();
        assert_eq!(sidecar, dir.path().join("clip.mp4.provenance.json"));

        let raw = std::fs::read_to_string(&sidecar).unwrap();
        assert!(!raw.contains("signed-secret"), "query string leaked: {raw}");
        let parsed: Provenance = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.server.as_deref(), Some("higgsfield"));
        assert_eq!(parsed.tool.as_deref(), Some("generate_video"));
        assert_eq!(parsed.model.as_deref(), Some("kling-v3"));
        assert_eq!(parsed.prompt.as_deref(), Some("neon rain"));
        assert_eq!(parsed.seed, Some(Value::from(42)));
        assert_eq!(parsed.params, Some(serde_json::json!({ "duration": 5 })));
        assert_eq!(parsed.source_host.as_deref(), Some("cdn.higgsfield.ai"));
        assert!(parsed.created_at.is_some());
    }

    #[test]
    fn merge_prefers_agent_fields_and_keeps_sanitized_source_host() {
        let _secrets = secrets::test_secrets_read();
        let base = Provenance {
            source_host: Some("https://cdn.fal.media/a.mp4?sig=xyz".into()),
            ..Provenance::default()
        };
        let agent = Provenance {
            provider: Some("fal".into()),
            model: Some("veo-3".into()),
            prompt: Some("ocean sunrise".into()),
            request_id: Some("req-1".into()),
            inputs: vec!["call_01".into()],
            ..Provenance::default()
        };
        let merged = base.merge(agent).sanitized();
        assert_eq!(merged.provider.as_deref(), Some("fal"));
        assert_eq!(merged.model.as_deref(), Some("veo-3"));
        assert_eq!(merged.prompt.as_deref(), Some("ocean sunrise"));
        assert_eq!(merged.request_id.as_deref(), Some("req-1"));
        assert_eq!(merged.inputs, vec!["call_01"]);
        assert_eq!(merged.source_host.as_deref(), Some("cdn.fal.media"));
        assert!(merged.created_at.is_some());
    }
}
