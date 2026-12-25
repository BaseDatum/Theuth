//! The `mail:` config section (CONTRACT.md §1).
//!
//! ```yaml
//! mail:
//!   accounts:
//!     - name: personal
//!       address: me@fastmail.com
//!       kind: jmap
//!       jmap: { session_url: https://api.fastmail.com }   # optional; else https://<domain>/.well-known/jmap
//!       password: "{{secret:fastmail_app_password}}"
//!       auth: basic                                       # or bearer (API token in the secret)
//!     - name: proton
//!       address: me@proton.me
//!       kind: imap
//!       imap: { host: 127.0.0.1, port: 1143, tls: starttls }
//!       smtp: { host: 127.0.0.1, port: 1025, tls: starttls }
//!       tls: { pin_sha256: "AA:BB:..." }                  # leaf cert DER SHA-256 (hex or base64)
//!       username: me@proton.me
//!       password: "{{secret:proton_bridge}}"
//! ```

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::backend::MailError;

/// `mail:` section.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct MailConfig {
    /// `false` registers no tools and polls nothing. Default `true`.
    pub enabled: Option<bool>,
    /// The accounts; the first is the default for tools called without `account`.
    pub accounts: Vec<AccountConfig>,
}

/// Which protocol an account speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    /// JMAP (RFC 8620/8621): Fastmail, Stalwart, Cyrus.
    #[default]
    Jmap,
    /// IMAP4rev1 for reading + SMTP submission for sending: Gmail, iCloud, Proton Bridge, ...
    Imap,
}

impl AccountKind {
    /// `jmap` | `imap`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jmap => "jmap",
            Self::Imap => "imap",
        }
    }
}

/// How the password secret is presented.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    /// Username + password (HTTP Basic for JMAP, `LOGIN`/`AUTH PLAIN` for IMAP/SMTP).
    #[default]
    Basic,
    /// The secret is a bearer/API token (JMAP `Authorization: Bearer`, IMAP/SMTP `XOAUTH2`).
    Bearer,
}

/// Transport security for IMAP/SMTP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    /// Implicit TLS (IMAPS 993, SMTPS 465).
    #[default]
    Tls,
    /// Plain connect, then `STARTTLS` (IMAP 143, submission 587, Proton Bridge).
    Starttls,
    /// No encryption. Refused unless the host is loopback.
    None,
}

/// `jmap:` block of a JMAP account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct JmapConfig {
    /// Where the JMAP session lives: a base URL (`https://api.fastmail.com`) or the full
    /// `.../.well-known/jmap` URL. Default `https://<address domain>/.well-known/jmap`.
    pub session_url: Option<String>,
    /// Skip TLS certificate checks. Only honoured for loopback hosts.
    pub accept_invalid_certs: bool,
}

/// `imap:` block of an IMAP account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImapConfig {
    /// Server host name.
    pub host: String,
    /// Port (993 implicit TLS, 143 STARTTLS, 1143 Proton Bridge).
    pub port: u16,
    /// Transport security. Default `tls`.
    #[serde(default)]
    pub tls: TlsMode,
    /// Skip TLS certificate checks (Proton Bridge's self-signed cert). Only honoured for loopback hosts.
    #[serde(default)]
    pub accept_invalid_certs: bool,
}

/// `smtp:` block of an IMAP account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SmtpConfig {
    /// Server host name.
    pub host: String,
    /// Port (465 implicit TLS, 587 STARTTLS, 1025 Proton Bridge).
    pub port: u16,
    /// Transport security. Default `tls`.
    #[serde(default)]
    pub tls: TlsMode,
    /// Skip TLS certificate checks. Only honoured for loopback hosts.
    #[serde(default)]
    pub accept_invalid_certs: bool,
}

/// `tls:` block of a mail account (certificate pinning).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TlsConfig {
    /// Pin IMAP and SMTP to the exact server leaf certificate whose DER bytes hash to this
    /// SHA-256 digest. Accepts 64-character hex (plain or colon/hyphen/space-separated) or
    /// base64, with an optional `sha256:` / `sha256/` prefix. With a pin set, that exact
    /// certificate (self-signed allowed) is accepted on any host and every other certificate is
    /// refused; without a pin, normal WebPKI verification applies and `accept_invalid_certs`
    /// stays loopback-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_sha256: Option<String>,
}

/// One account in `mail.accounts`.
///
/// In `config.yaml` `password` is a vault reference `{{secret:NAME}}`, never a literal. Over the
/// `mail_account_*` RPCs it is the bare secret `NAME` (see [`AccountConfig::secret_name`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountConfig {
    /// Unique handle the tools take as `account` (`[A-Za-z0-9._-]`, ≤ 64).
    pub name: String,
    /// The account's own address; `From:` of everything it sends.
    pub address: String,
    /// `From:` display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Protocol.
    #[serde(default)]
    pub kind: AccountKind,
    /// JMAP settings (`kind: jmap`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jmap: Option<JmapConfig>,
    /// IMAP settings (`kind: imap`, required).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imap: Option<ImapConfig>,
    /// SMTP settings (`kind: imap`, required for sending).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smtp: Option<SmtpConfig>,
    /// Account-wide TLS options (`pin_sha256` for IMAP/SMTP certificate pinning).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<TlsConfig>,
    /// Login name. Default: `address`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// `{{secret:NAME}}` in config; `NAME` over RPC.
    pub password: String,
    /// How `password` is presented. Default `basic`.
    #[serde(default)]
    pub auth: AuthKind,
    /// Inbound watching (Attention items, `mail.new`, `on: event` routines). Absent = on,
    /// `INBOX`, poll fallback every 300 s ([`crate::inbound::WatchConfig`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<crate::inbound::WatchConfig>,
}

/// The `NAME` of a `{{secret:NAME}}` reference, or `None` when `s` is not exactly one.
#[must_use]
pub fn secret_ref_name(s: &str) -> Option<&str> {
    let name = s
        .trim()
        .strip_prefix("{{secret:")?
        .strip_suffix("}}")?
        .trim();
    valid_secret_name(name).then_some(name)
}

fn valid_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
}

/// Whether `host` is this machine.
#[must_use]
pub fn is_loopback(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost")
        || h.parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

impl AccountConfig {
    /// The login name: `username`, else `address`.
    #[must_use]
    pub fn login(&self) -> &str {
        self.username
            .as_deref()
            .filter(|u| !u.trim().is_empty())
            .unwrap_or(&self.address)
    }

    /// The vault secret `NAME` in `password` (`{{secret:NAME}}` or a bare valid name).
    #[must_use]
    pub fn secret_name(&self) -> Option<&str> {
        secret_ref_name(&self.password).or_else(|| {
            let p = self.password.trim();
            valid_secret_name(p).then_some(p)
        })
    }

    /// The domain of `address`.
    #[must_use]
    pub fn domain(&self) -> &str {
        self.address.rsplit_once('@').map_or("", |(_, d)| d)
    }

    /// Where to fetch the JMAP session: `(base, full_url)`. `base` is what `jmap_client`
    /// appends `/.well-known/jmap` to.
    #[must_use]
    pub fn jmap_session_base(&self) -> String {
        let configured = self
            .jmap
            .as_ref()
            .and_then(|j| j.session_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match configured {
            Some(u) => {
                let u = u.trim_end_matches('/');
                let u = u.strip_suffix("/.well-known/jmap").unwrap_or(u);
                // A non-well-known session path (`https://api.fastmail.com/jmap/session`):
                // servers redirect `/.well-known/jmap` to it, so start from the origin.
                match url::Url::parse(u) {
                    Ok(p)
                        if p.path() != "/" && !p.path().is_empty() && p.path().contains("jmap") =>
                    {
                        p.origin().ascii_serialization()
                    }
                    _ => u.to_owned(),
                }
            }
            None => format!("https://{}", self.domain()),
        }
    }

    /// Parsed `tls.pin_sha256`, if configured and non-empty.
    pub fn tls_pin(&self) -> Result<Option<crate::tls::PinSha256>, MailError> {
        let Some(raw) = self
            .tls
            .as_ref()
            .and_then(|t| t.pin_sha256.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        crate::tls::PinSha256::parse(raw).map(Some).map_err(|e| {
            MailError::Config(format!("mail account `{}`: tls.pin_sha256: {e}", self.name))
        })
    }

    /// Check what can be checked without the network. `password` must be `{{secret:NAME}}`.
    pub fn validate(&self) -> Result<(), MailError> {
        let bad = |m: String| {
            Err(MailError::Config(format!(
                "mail account `{}`: {m}",
                self.name
            )))
        };
        if self.name.is_empty()
            || self.name.len() > 64
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return bad("name must be 1-64 characters of letters, digits, `.`, `_` or `-`".into());
        }
        let Some((local, domain)) = self.address.trim().rsplit_once('@') else {
            return bad(format!(
                "address `{}` is not an email address",
                self.address
            ));
        };
        if local.is_empty() || domain.is_empty() || self.address.contains(char::is_whitespace) {
            return bad(format!(
                "address `{}` is not an email address",
                self.address
            ));
        }
        if secret_ref_name(&self.password).is_none() {
            return bad(
                "password must be a vault reference `{{secret:NAME}}`, never the password itself"
                    .into(),
            );
        }
        let pin = self.tls_pin()?;
        match self.kind {
            AccountKind::Jmap => {
                if pin.is_some() {
                    return bad("tls.pin_sha256 is only supported for `kind: imap` accounts".into());
                }
                if let Some(j) = &self.jmap {
                    if let Some(u) = j.session_url.as_deref().filter(|u| !u.trim().is_empty()) {
                        let Ok(p) = url::Url::parse(u.trim()) else {
                            return bad(format!("jmap.session_url `{u}` is not a URL"));
                        };
                        let host = p.host_str().unwrap_or("");
                        if p.scheme() != "https" && !(p.scheme() == "http" && is_loopback(host)) {
                            return bad(
                                "jmap.session_url must be https (http only on localhost)".into()
                            );
                        }
                        if j.accept_invalid_certs && !is_loopback(host) {
                            return bad(
                                "jmap.accept_invalid_certs is only allowed for localhost".into()
                            );
                        }
                    } else if j.accept_invalid_certs {
                        return bad(
                            "jmap.accept_invalid_certs is only allowed for localhost".into()
                        );
                    }
                }
            }
            AccountKind::Imap => {
                let Some(imap) = &self.imap else {
                    return bad("kind imap needs an `imap:` block (host, port, tls)".into());
                };
                check_server(
                    "imap",
                    &imap.host,
                    imap.port,
                    imap.tls,
                    imap.accept_invalid_certs,
                )
                .or_else(bad)?;
                let Some(smtp) = &self.smtp else {
                    return bad("kind imap needs an `smtp:` block (host, port, tls)".into());
                };
                check_server(
                    "smtp",
                    &smtp.host,
                    smtp.port,
                    smtp.tls,
                    smtp.accept_invalid_certs,
                )
                .or_else(bad)?;
            }
        }
        Ok(())
    }

    /// The RPC form: `password` reduced to the bare secret name.
    #[must_use]
    pub fn to_rpc(&self) -> Self {
        let mut a = self.clone();
        if let Some(n) = self.secret_name() {
            a.password = n.to_owned();
        }
        a
    }

    /// From the RPC form: a bare secret name (or a `{{secret:NAME}}`) becomes `{{secret:NAME}}`.
    /// Anything else is refused: the UI stores the password in the vault first.
    pub fn from_rpc(mut self) -> Result<Self, MailError> {
        let Some(name) = self.secret_name().map(str::to_owned) else {
            return Err(MailError::Config(format!(
                "mail account `{}`: password must be the name of a vault secret",
                self.name
            )));
        };
        self.password = format!("{{{{secret:{name}}}}}");
        Ok(self)
    }
}

fn check_server(
    what: &str,
    host: &str,
    port: u16,
    tls: TlsMode,
    accept_invalid_certs: bool,
) -> Result<(), String> {
    if host.trim().is_empty() || host.contains(char::is_whitespace) {
        return Err(format!("{what}.host is empty or malformed"));
    }
    if port == 0 {
        return Err(format!("{what}.port must be 1-65535"));
    }
    if tls == TlsMode::None && !is_loopback(host) {
        return Err(format!("{what}.tls: none is only allowed for localhost"));
    }
    if accept_invalid_certs && !is_loopback(host) {
        return Err(format!(
            "{what}.accept_invalid_certs is only allowed for localhost (Proton Bridge)"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jmap(password: &str) -> AccountConfig {
        AccountConfig {
            name: "personal".into(),
            address: "me@example.com".into(),
            display_name: None,
            kind: AccountKind::Jmap,
            jmap: None,
            imap: None,
            smtp: None,
            tls: None,
            username: None,
            password: password.into(),
            auth: AuthKind::Basic,
            watch: None,
        }
    }

    #[test]
    fn parses_the_documented_yaml() {
        let y = r#"
accounts:
  - name: personal
    address: me@fastmail.com
    kind: jmap
    jmap: { session_url: "https://api.fastmail.com/jmap/session" }
    password: "{{secret:fm}}"
  - name: proton
    address: me@proton.me
    kind: imap
    imap: { host: 127.0.0.1, port: 1143, tls: starttls, accept_invalid_certs: true }
    smtp: { host: 127.0.0.1, port: 1025, tls: starttls }
    username: me@proton.me
    password: "{{secret:bridge}}"
    auth: basic
"#;
        let c: MailConfig = serde_yaml::from_str(y).unwrap();
        assert_eq!(c.accounts.len(), 2);
        for a in &c.accounts {
            a.validate().unwrap();
        }
        assert_eq!(
            c.accounts[0].jmap_session_base(),
            "https://api.fastmail.com"
        );
        assert_eq!(c.accounts[1].imap.as_ref().unwrap().tls, TlsMode::Starttls);
        assert_eq!(c.accounts[1].secret_name(), Some("bridge"));
    }

    #[test]
    fn refuses_literal_passwords_and_remote_insecure_tls() {
        assert!(jmap("hunter2 hunter2").validate().is_err());
        assert!(jmap("{{secret:ok}}").validate().is_ok());
        let mut a = jmap("{{secret:ok}}");
        a.kind = AccountKind::Imap;
        assert!(a.validate().is_err(), "imap needs imap+smtp blocks");
        a.imap = Some(ImapConfig {
            host: "imap.example.com".into(),
            port: 993,
            tls: TlsMode::Tls,
            accept_invalid_certs: true,
        });
        a.smtp = Some(SmtpConfig {
            host: "smtp.example.com".into(),
            port: 465,
            tls: TlsMode::Tls,
            accept_invalid_certs: false,
        });
        assert!(a.validate().is_err(), "invalid certs only on loopback");
        a.imap.as_mut().unwrap().accept_invalid_certs = false;
        a.validate().unwrap();
        a.smtp.as_mut().unwrap().tls = TlsMode::None;
        assert!(a.validate().is_err());
    }

    #[test]
    fn session_base_defaults_and_rpc_round_trip() {
        let a = jmap("{{secret:fm}}");
        assert_eq!(a.jmap_session_base(), "https://example.com");
        let mut b = a.clone();
        b.jmap = Some(JmapConfig {
            session_url: Some("http://127.0.0.1:8080/.well-known/jmap".into()),
            accept_invalid_certs: false,
        });
        assert_eq!(b.jmap_session_base(), "http://127.0.0.1:8080");
        b.validate().unwrap();
        let rpc = a.to_rpc();
        assert_eq!(rpc.password, "fm");
        assert_eq!(rpc.from_rpc().unwrap().password, "{{secret:fm}}");
        assert!(jmap("has space").from_rpc().is_err());
        assert!(is_loopback("[::1]") && is_loopback("localhost") && !is_loopback("10.0.0.1"));
    }

    #[test]
    fn validates_tls_pin_sha256_in_yaml_and_config() {
        let pin = crate::tls::PinSha256::from_der(b"proton bridge cert");
        let y = format!(
            r#"
accounts:
  - name: proton
    address: me@proton.me
    kind: imap
    imap: {{ host: 127.0.0.1, port: 1143, tls: starttls }}
    smtp: {{ host: 127.0.0.1, port: 1025, tls: starttls }}
    tls:
      pin_sha256: "{}"
    password: "{{{{secret:bridge}}}}"
"#,
            pin.to_colon_hex()
        );
        let c: MailConfig = serde_yaml::from_str(&y).unwrap();
        c.accounts[0].validate().unwrap();
        assert_eq!(c.accounts[0].tls_pin().unwrap(), Some(pin));

        // Base64 form works and allows remote host without accept_invalid_certs.
        let mut remote = c.accounts[0].clone();
        remote.imap.as_mut().unwrap().host = "mail.example.com".into();
        remote.smtp.as_mut().unwrap().host = "mail.example.com".into();
        remote.tls = Some(TlsConfig {
            pin_sha256: Some(format!("sha256/{}", pin.to_base64())),
        });
        remote.validate().unwrap();
        assert_eq!(remote.tls_pin().unwrap(), Some(pin));

        // Malformed pin fails validation.
        remote.tls = Some(TlsConfig {
            pin_sha256: Some("not-a-pin".into()),
        });
        assert!(remote.validate().is_err());

        // JMAP accounts do not support tls.pin_sha256.
        let mut j = jmap("{{secret:fm}}");
        j.tls = Some(TlsConfig {
            pin_sha256: Some(pin.to_hex()),
        });
        assert!(j.validate().is_err());
    }
}
