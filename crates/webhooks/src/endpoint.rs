//! Webhook endpoint YAML configuration (`<data_dir>/events/<name>.yaml`), validation, and hashing
//! (design doc 231 §2).

use std::io::Write as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ipnet::IpNet;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

/// Default maximum request body size: 1 MiB.
pub const DEFAULT_MAX_BODY: u64 = 1024 * 1024;

/// Hard ceiling for `max_body`: 5 MiB.
pub const HARD_MAX_BODY: u64 = 5 * 1024 * 1024;

/// Default secret rotation grace window: 24 hours.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(24 * 3600);

/// Required length of an endpoint URL `id`.
pub const ENDPOINT_ID_LEN: usize = 16;

const ID_ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Verification scheme for a webhook endpoint (design 231 §2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    /// GitHub (`X-Hub-Signature-256: sha256=<hex>`).
    Github,
    /// Stripe (`Stripe-Signature: t=<ts>,v1=<hex>[,v1=…]`).
    Stripe,
    /// Slack (`X-Slack-Signature: v0=<hex>`, `X-Slack-Request-Timestamp`).
    Slack,
    /// Standard Webhooks (`webhook-signature: v1,<b64>`, `webhook-id`, `webhook-timestamp`).
    Standard,
    /// Generic HMAC configured via `hmac:`.
    Hmac,
    /// `Authorization: Bearer <secret>` (weak; for senders that cannot sign).
    Bearer,
}

impl Scheme {
    /// Lowercase scheme label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Stripe => "stripe",
            Self::Slack => "slack",
            Self::Standard => "standard",
            Self::Hmac => "hmac",
            Self::Bearer => "bearer",
        }
    }
}

/// HMAC digest algorithm for `scheme: hmac`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum HmacAlgo {
    /// HMAC-SHA256.
    Sha256,
    /// HMAC-SHA1.
    Sha1,
}

/// HMAC signature encoding for `scheme: hmac`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum HmacEncoding {
    /// Hexadecimal digest.
    Hex,
    /// Standard Base64 digest.
    Base64,
}

/// Generic HMAC configuration block (`scheme: hmac` only).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct HmacConfig {
    /// HTTP header name carrying the signature.
    pub header: String,
    /// Digest algorithm (`sha256` or `sha1`).
    pub algo: HmacAlgo,
    /// Digest encoding (`hex` or `base64`).
    pub encoding: HmacEncoding,
    /// Optional literal prefix before the encoded signature (e.g. `"sha256="`).
    #[serde(default)]
    pub prefix: String,
}

/// Where to extract an event type or delivery id for `hmac`/`bearer` endpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldSource {
    /// HTTP header value (`header:<Name>`).
    Header(String),
    /// Dotted JSON body path (`json:<a.b.0.c>`).
    Json(String),
}

impl FieldSource {
    /// Parse `"header:<Name>"` or `"json:<dotted.path>"`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if let Some(h) = raw.strip_prefix("header:") {
            let h = h.trim();
            if h.is_empty() {
                return Err("header source must name an HTTP header".to_owned());
            }
            http::HeaderName::from_bytes(h.as_bytes())
                .map_err(|_| format!("invalid HTTP header name {h:?}"))?;
            Ok(Self::Header(h.to_owned()))
        } else if let Some(path) = raw.strip_prefix("json:") {
            let path = path.trim();
            if path.is_empty() || path.split('.').any(str::is_empty) {
                return Err(format!("invalid json path {path:?}"));
            }
            Ok(Self::Json(path.to_owned()))
        } else {
            Err(format!(
                "invalid field source {raw:?}; expected \"header:<Name>\" or \"json:<dotted.path>\""
            ))
        }
    }

    /// Format back into YAML string form.
    pub fn as_yaml_string(&self) -> String {
        match self {
            Self::Header(h) => format!("header:{h}"),
            Self::Json(p) => format!("json:{p}"),
        }
    }
}

/// Accepts either a human byte size string (`"1MiB"`) or a raw byte count integer in YAML.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BodySizeSpec {
    /// Human-readable size string (e.g. `"1MiB"`, `"512KiB"`).
    Text(String),
    /// Exact number of bytes.
    Bytes(u64),
}

/// On-disk YAML representation of `<data_dir>/events/<name>.yaml`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointFile {
    /// 16-char `[A-Za-z0-9]` random identifier used in `/e/<id>`.
    pub id: String,
    /// Verification preset.
    pub scheme: Scheme,
    /// Vault secret name (`[A-Za-z0-9_.-]{1,64}`, dots not slashes).
    pub secret: String,
    /// Rotation grace duration (default `"24h"`).
    #[serde(default = "default_grace_str")]
    pub grace: String,
    /// Maximum body size (default `"1MiB"`, hard ceiling `5MiB`).
    #[serde(default = "default_max_body_spec")]
    pub max_body: BodySizeSpec,
    /// Optional CIDR allowlist checked against the PROXY v2 visitor address.
    #[serde(default)]
    pub allow_ips: Vec<String>,
    /// Whether this endpoint accepts requests (default `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional human-readable description.
    #[serde(default)]
    pub note: String,
    /// Required for `scheme: hmac`, disallowed for all other schemes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hmac: Option<HmacConfig>,
    /// Optional event-type extraction rule (`header:<Name>` or `json:<path>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_from: Option<String>,
    /// Optional delivery-id extraction rule (`header:<Name>` or `json:<path>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_from: Option<String>,
}

fn default_grace_str() -> String {
    "24h".to_owned()
}

fn default_max_body_spec() -> BodySizeSpec {
    BodySizeSpec::Text("1MiB".to_owned())
}

fn default_true() -> bool {
    true
}

/// Validated webhook endpoint loaded from `<data_dir>/events/<name>.yaml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// File stem (`[a-z0-9][a-z0-9-]{0,31}`).
    pub name: String,
    /// Lowercase hex SHA-256 of the raw YAML file bytes.
    pub sha256: String,
    /// 16-char `[A-Za-z0-9]` URL path identifier.
    pub id: String,
    /// Verification preset.
    pub scheme: Scheme,
    /// Vault secret name.
    pub secret: String,
    /// Previous-version acceptance window after secret rotation.
    pub grace: Duration,
    /// Maximum request body size in bytes (1..=5 MiB).
    pub max_body: u64,
    /// Parsed CIDR allowlist (empty = allow any IP).
    pub allow_ips: Vec<IpNet>,
    /// Whether this endpoint is enabled in its YAML file.
    pub enabled: bool,
    /// Human-readable description.
    pub note: String,
    /// Generic HMAC config (present iff `scheme == Scheme::Hmac`).
    pub hmac: Option<HmacConfig>,
    /// Optional event type extractor.
    pub type_from: Option<FieldSource>,
    /// Optional delivery id extractor.
    pub id_from: Option<FieldSource>,
}

/// Lowercase hex SHA-256 of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Check that `name` matches `[a-z0-9][a-z0-9-]{0,31}`.
pub fn valid_endpoint_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Check that `id` is 16 chars of `[A-Za-z0-9]`.
pub fn valid_endpoint_id(id: &str) -> bool {
    id.len() == ENDPOINT_ID_LEN && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Check that `secret` is a valid vault secret name (`[A-Za-z0-9_.-]{1,64}`, no slashes).
pub fn valid_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Generate a random 16-char `[A-Za-z0-9]` endpoint identifier using rejection sampling.
pub fn generate_id() -> String {
    let mut out = String::with_capacity(ENDPOINT_ID_LEN);
    // 62 * 4 = 248: rejecting >= 248 avoids modulo bias.
    const LIMIT: u8 = 248;
    while out.len() < ENDPOINT_ID_LEN {
        let buf: [u8; 32] = rand::random();
        for b in buf {
            if b < LIMIT {
                out.push(ID_ALPHABET[(b % 62) as usize] as char);
                if out.len() == ENDPOINT_ID_LEN {
                    break;
                }
            }
        }
    }
    out
}

/// Generate a fresh signing secret: 32 random bytes as hex (or `"whsec_" + base64` for `Standard`).
pub fn generate_secret(scheme: Scheme) -> Zeroizing<String> {
    let raw = Zeroizing::new(rand::random::<[u8; 32]>());
    match scheme {
        Scheme::Standard => Zeroizing::new(format!("whsec_{}", B64.encode(*raw))),
        _ => Zeroizing::new(hex::encode(*raw)),
    }
}

/// Parse a `max_body` string (e.g. `"1MiB"`, `"512KiB"`, `"65536"`) or integer and enforce the
/// `1..=5MiB` ceiling.
pub fn parse_max_body(spec: &BodySizeSpec) -> Result<u64, String> {
    let bytes = match spec {
        BodySizeSpec::Bytes(n) => *n,
        BodySizeSpec::Text(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err("max_body cannot be empty".to_owned());
            }
            bytesize::ByteSize::from_str(trimmed)
                .map(|b| b.as_u64())
                .map_err(|e| format!("invalid max_body {trimmed:?}: {e}"))?
        }
    };
    if bytes == 0 {
        return Err("max_body must be greater than 0".to_owned());
    }
    if bytes > HARD_MAX_BODY {
        return Err(format!(
            "max_body {bytes} exceeds hard ceiling of {HARD_MAX_BODY} bytes (5MiB)"
        ));
    }
    Ok(bytes)
}

/// Parse a CIDR string (`"192.0.2.0/24"`) or bare IP (`"192.0.2.1"` → `/32` or `/128`).
pub fn parse_cidr(raw: &str) -> Result<IpNet, String> {
    let s = raw.trim();
    if let Ok(net) = IpNet::from_str(s) {
        return Ok(net);
    }
    if let Ok(ip) = IpAddr::from_str(s) {
        return Ok(IpNet::from(ip));
    }
    Err(format!("invalid CIDR or IP address {raw:?}"))
}

/// Parse and validate raw endpoint YAML bytes for `name`, computing `sha256` over the exact bytes.
pub fn parse_bytes(name: &str, bytes: &[u8]) -> Result<Endpoint, String> {
    if !valid_endpoint_name(name) {
        return Err(format!(
            "invalid endpoint name {name:?}; expected [a-z0-9][a-z0-9-]{{0,31}}"
        ));
    }
    let sha256 = sha256_hex(bytes);
    let text = std::str::from_utf8(bytes).map_err(|e| format!("endpoint file is not UTF-8: {e}"))?;
    let raw: EndpointFile =
        serde_yaml::from_str(text).map_err(|e| format!("invalid YAML: {e}"))?;
    validate_file(name, sha256, raw)
}

/// Validate a parsed [`EndpointFile`] into an [`Endpoint`].
pub fn validate_file(name: &str, sha256: String, raw: EndpointFile) -> Result<Endpoint, String> {
    if !valid_endpoint_name(name) {
        return Err(format!(
            "invalid endpoint name {name:?}; expected [a-z0-9][a-z0-9-]{{0,31}}"
        ));
    }
    if !valid_endpoint_id(&raw.id) {
        return Err(format!(
            "invalid endpoint id {:?}; expected 16 chars [A-Za-z0-9]",
            raw.id
        ));
    }
    if !valid_secret_name(&raw.secret) {
        return Err(format!(
            "invalid secret name {:?}; expected [A-Za-z0-9_.-]{{1,64}} (dots, not slashes)",
            raw.secret
        ));
    }
    let grace = humantime::parse_duration(raw.grace.trim())
        .map_err(|e| format!("invalid grace duration {:?}: {e}", raw.grace))?;
    let max_body = parse_max_body(&raw.max_body)?;
    let mut allow_ips = Vec::with_capacity(raw.allow_ips.len());
    for entry in &raw.allow_ips {
        allow_ips.push(parse_cidr(entry)?);
    }

    let mut hmac = raw.hmac;
    match (raw.scheme, &mut hmac) {
        (Scheme::Hmac, None) => {
            return Err("scheme \"hmac\" requires an `hmac:` block".to_owned());
        }
        (Scheme::Hmac, Some(cfg)) => {
            let trimmed = cfg.header.trim();
            if trimmed.is_empty() {
                return Err("hmac.header cannot be empty".to_owned());
            }
            http::HeaderName::from_bytes(trimmed.as_bytes())
                .map_err(|_| format!("invalid hmac.header {:?}", cfg.header))?;
            cfg.header = trimmed.to_owned();
        }
        (other, Some(_)) => {
            return Err(format!(
                "`hmac:` block is only allowed for scheme \"hmac\", not {:?}",
                other.as_str()
            ));
        }
        (_, None) => {}
    }

    let type_from = raw
        .type_from
        .as_deref()
        .map(FieldSource::parse)
        .transpose()
        .map_err(|e| format!("type_from: {e}"))?;
    let id_from = raw
        .id_from
        .as_deref()
        .map(FieldSource::parse)
        .transpose()
        .map_err(|e| format!("id_from: {e}"))?;

    Ok(Endpoint {
        name: name.to_owned(),
        sha256,
        id: raw.id,
        scheme: raw.scheme,
        secret: raw.secret,
        grace,
        max_body,
        allow_ips,
        enabled: raw.enabled,
        note: raw.note,
        hmac,
        type_from,
        id_from,
    })
}

/// Render an [`EndpointFile`] to YAML.
pub fn render_yaml(file: &EndpointFile) -> Result<String, String> {
    serde_yaml::to_string(file).map_err(|e| format!("serialize endpoint YAML: {e}"))
}

static WRITE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically write `<dir>/<name>.yaml` (unique temp file + fsync + rename, mode `0600` on Unix).
pub fn write_atomic(dir: &Path, name: &str, content: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let target = dir.join(format!("{name}.yaml"));
    let seq = WRITE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nonce: u32 = rand::random();
    let tmp = dir.join(format!(
        ".{name}.{}.{seq}.{nonce:08x}.tmp",
        std::process::id()
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let res = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &target)?;
        Ok(target)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Read `<dir>/<name>.yaml` and return `(raw_bytes, parsed_result)`.
pub fn read_file(path: &Path) -> std::io::Result<(Vec<u8>, Result<Endpoint, String>)> {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let bytes = std::fs::read(path)?;
    let parsed = parse_bytes(name, &bytes);
    Ok((bytes, parsed))
}

/// Flip only the `enabled` field in memory from already-verified YAML bytes and return
/// `(new_bytes, validated_endpoint)`. Never touches the filesystem.
pub fn rewrite_enabled_bytes(
    name: &str,
    prev_bytes: &[u8],
    enabled: bool,
) -> Result<(Vec<u8>, Endpoint), String> {
    let text = std::str::from_utf8(prev_bytes)
        .map_err(|e| format!("endpoint file is not UTF-8: {e}"))?;
    let mut raw: EndpointFile =
        serde_yaml::from_str(text).map_err(|e| format!("invalid YAML: {e}"))?;
    raw.enabled = enabled;
    let yaml = render_yaml(&raw)?;
    let ep = parse_bytes(name, yaml.as_bytes())?;
    Ok((yaml.into_bytes(), ep))
}

/// Update only the `enabled` field of an existing YAML file on disk and return the new bytes.
pub fn rewrite_enabled(path: &Path, enabled: bool) -> Result<(Vec<u8>, Endpoint), String> {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("invalid endpoint path {}", path.display()))?;
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let (new_bytes, ep) = rewrite_enabled_bytes(name, &bytes, enabled)?;
    let yaml = std::str::from_utf8(&new_bytes).map_err(|e| format!("utf8: {e}"))?;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    write_atomic(dir, name, yaml).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok((new_bytes, ep))
}

/// Convert a validated [`Endpoint`] back into an [`EndpointFile`] for serialization.
impl Endpoint {
    /// Whether `ip` (after canonicalizing IPv4-mapped IPv6) passes `allow_ips`.
    pub fn allows_ip(&self, ip: IpAddr) -> bool {
        if self.allow_ips.is_empty() {
            return true;
        }
        let canon = ip.to_canonical();
        self.allow_ips.iter().any(|net| net.contains(&canon))
    }
}
