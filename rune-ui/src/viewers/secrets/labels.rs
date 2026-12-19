//! Human-readable kind/source/status labels and pure formatting helpers for the Secrets Vault.
//!
//! Ports `crates/desktop/ui/src/components/library/secrets/labels.ts` and implements the frozen
//! [`kind_label`] helper.
//!
//! Owned by lane `secrets-vault-list`.

use crate::wire::types::{
    AwsFormat, BwKind, ConnInfo, ConnStatus, DestinationView, ExtEntry, SecretSourceKind,
    SecretsKind, SendStatus,
};

use super::types::Backend;

/// The four always-ask directions (D6); `Send` is Bitwarden only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Read,
    Write,
    Delete,
    Send,
}

impl Direction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Delete => "delete",
            Self::Send => "send",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "delete" => Some(Self::Delete),
            "send" => Some(Self::Send),
            _ => None,
        }
    }
}

/// Parsed parts of a `secret:<backend>/<conn>:<direction>` always-ask key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedAskKey {
    pub backend: Backend,
    pub conn: String,
    pub dir: Direction,
}

/// One revealable value reference on an external entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueRef {
    pub label: String,
    pub r#ref: String,
}

/// Human-readable label for a secret/entry/unlock kind (frozen seam).
pub fn kind_label(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "login" => "Login",
        "api_key" | "apikey" | "api-key" => "API Key",
        "env" | "environment" => "Env",
        "note" | "secure_note" | "secure-note" => "Secure Note",
        "string" => "String",
        "json" => "JSON",
        "binary" => "Binary",
        "card" => "Card",
        "identity" => "Identity",
        "ssh_key" | "ssh-key" => "SSH Key",
        "password" => "Master Password",
        "keychain" => "OS Keychain",
        "device" => "Paired Device",
        "file" => "File",
        "text" => "Text",
        "local" => "Local Vault",
        "external" => "External",
        "send" => "Send",
        _ => "Secret",
    }
}

/// Human-readable label for a [`SecretSourceKind`].
pub fn source_kind_label(kind: SecretSourceKind) -> &'static str {
    match kind {
        SecretSourceKind::Vault => "Local vault",
        SecretSourceKind::Bw => "Bitwarden",
        SecretSourceKind::Aws => "AWS",
        SecretSourceKind::External => "External",
    }
}

/// Human-readable label for a [`SecretsKind`] unlock method.
pub fn unlock_kind_label(kind: SecretsKind) -> &'static str {
    match kind {
        SecretsKind::Keychain => "OS Keychain",
        SecretsKind::Password => "Master password",
        SecretsKind::Device => "Paired device",
        SecretsKind::File => "Key file",
    }
}

/// Human-readable label for a [`SendStatus`].
pub fn send_status_label(status: SendStatus) -> &'static str {
    match status {
        SendStatus::Active => "active",
        SendStatus::Expired => "expired",
        SendStatus::UsedUp => "used up",
        SendStatus::Revoked => "revoked",
        SendStatus::DeletedByBitwarden => "deleted by bitwarden",
    }
}

/// `AWS` / `Bitwarden`; a backend this build does not know shows its id.
pub fn backend_label(backend: &str) -> &str {
    match Backend::parse(backend) {
        Some(Backend::Aws) => "AWS",
        Some(Backend::Bw) => "Bitwarden",
        None => backend,
    }
}

/// `secret:<backend>/<conn>:<direction>`, the 219 entry D6 seeds.
pub fn always_ask_key(backend: &str, conn: &str, dir: Direction) -> String {
    format!("secret:{backend}/{conn}:{}", dir.as_str())
}

/// The parts of a `secret:` always-ask key, or `None` for anything else
/// (a tool name, `mcp:<server>`).
///
/// Mirrors `/^secret:(aws|bw)\/([a-z0-9-]{1,32}):(read|write|delete|send)$/`.
pub fn parse_ask_key(key: &str) -> Option<ParsedAskKey> {
    let rest = key.strip_prefix("secret:")?;
    let (backend_str, after_slash) = rest.split_once('/')?;
    let backend = Backend::parse(backend_str)?;
    let (conn, dir_str) = after_slash.split_once(':')?;
    if conn.is_empty() || conn.len() > 32 {
        return None;
    }
    if !conn
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    let dir = Direction::parse(dir_str)?;
    Some(ParsedAskKey {
        backend,
        conn: conn.to_owned(),
        dir,
    })
}

/// §8: `personal (Bitwarden) · read` for a `secret:` key; `None` for any other entry.
pub fn secret_ask_label(key: &str) -> Option<String> {
    let parsed = parse_ask_key(key)?;
    Some(format!(
        "{} ({}) · {}",
        parsed.conn,
        backend_label(parsed.backend.as_str()),
        parsed.dir.as_str()
    ))
}

/// Every always-ask key the connections can carry (Approvals' autocomplete, so a removed one can be put back).
pub fn ask_keys_of(conns: &[ConnInfo]) -> Vec<String> {
    let mut out = Vec::new();
    for c in conns {
        out.push(always_ask_key(&c.backend, &c.conn, Direction::Read));
        out.push(always_ask_key(&c.backend, &c.conn, Direction::Write));
        out.push(always_ask_key(&c.backend, &c.conn, Direction::Delete));
        if c.backend == "bw" {
            out.push(always_ask_key(&c.backend, &c.conn, Direction::Send));
        }
    }
    out
}

/// The status dot's word (§9.1).
pub fn status_label(status: &ConnStatus) -> &'static str {
    match status {
        ConnStatus::Ready => "ready",
        ConnStatus::Locked => "locked",
        ConnStatus::LoggedOut => "logged out",
        ConnStatus::Expired { .. } => "expired",
        ConnStatus::Error { .. } => "error",
        ConnStatus::Unsupported { .. } => "unsupported",
    }
}

/// The status's second line: the SSO hint, or the probe/unsupported error.
pub fn status_detail(status: &ConnStatus) -> Option<&str> {
    match status {
        ConnStatus::Expired { detail } => Some(detail.hint.as_str()),
        ConnStatus::Error { detail } | ConnStatus::Unsupported { detail } => Some(detail.as_str()),
        ConnStatus::Ready | ConnStatus::Locked | ConnStatus::LoggedOut => None,
    }
}

/// `{{secret:<ref>[#key]}}`: what Copy reference puts on the clipboard. Never a value.
pub fn placeholder_of(reference: &str, key: Option<&str>) -> String {
    match key.filter(|k| !k.is_empty()) {
        Some(k) => format!("{{{{secret:{reference}#{k}}}}}"),
        None => format!("{{{{secret:{reference}}}}}"),
    }
}

/// The refs of an entry that carry a value (§9.1 Reveal): AWS the whole secret plus each known
/// JSON key; Bitwarden each field.
pub fn value_refs(entry: &ExtEntry, backend: &str) -> Vec<ValueRef> {
    if backend == "aws" {
        if entry.kind == "binary" {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(1 + entry.keys.len());
        out.push(ValueRef {
            label: "value".to_owned(),
            r#ref: entry.r#ref.clone(),
        });
        for k in &entry.keys {
            out.push(ValueRef {
                label: k.clone(),
                r#ref: format!("{}#{k}", entry.r#ref),
            });
        }
        return out;
    }
    entry
        .keys
        .iter()
        .map(|k| ValueRef {
            label: k.clone(),
            r#ref: format!("{}#{k}", entry.r#ref),
        })
        .collect()
}

/// §9.2's strip: `Bitwarden · personal › Personal / theuth · new login "GitHub — CI"`, or
/// `AWS · prod (work-admin, eu-west-1) · app/ci/token · JSON · KMS alias/app`.
pub fn destination_line(d: &DestinationView) -> String {
    if d.backend == "aws" {
        let summary = d.summary.replace(" · ", ", ");
        let mut parts = vec![
            format!("AWS · {} ({summary})", d.connection),
            d.name.clone(),
        ];
        if d.format == Some(AwsFormat::Json) {
            parts.push("JSON".to_owned());
        }
        if let Some(kms) = d.kms_key_id.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("KMS {kms}"));
        }
        if d.replace.is_some() {
            parts.push("replaces".to_owned());
        }
        return parts.join(" · ");
    }

    let root = d.org.as_deref().unwrap_or("Personal");
    let sub = if d.org.is_some() {
        d.collection.as_deref()
    } else {
        d.folder.as_deref()
    };
    let place = match sub.filter(|s| !s.is_empty()) {
        Some(s) => format!("{root} / {s}"),
        None => root.to_owned(),
    };
    let kind = if d.item == Some(BwKind::SecureNote) {
        "secure note"
    } else {
        "login"
    };
    let verb = if d.replace.is_some() {
        "replaces"
    } else {
        "new"
    };
    format!(
        "Bitwarden · {} › {place} · {verb} {kind} \"{}\"",
        d.connection, d.name
    )
}

/// The server's Premium refusal for a file Send (§12.3's mapped error).
pub fn premium_refusal(message: &str) -> bool {
    message
        .to_ascii_lowercase()
        .contains("file sends need premium")
}

/// Human-readable binary byte size (`512 B`, `14.2 KB`, `1.2 MB`).
pub fn bytes_label(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}
