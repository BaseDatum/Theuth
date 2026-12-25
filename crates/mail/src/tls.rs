//! Shared TLS verification, certificate pinning, connection errors, and fingerprint probing
//! for IMAP, SMTP, and IMAP IDLE.
//!
//! When `tls.pin_sha256` is configured on an account, [`PinnedCertVerifier`] checks the SHA-256
//! digest of the server's leaf certificate in DER form (`end_entity.as_ref()`). That exact
//! certificate (including self-signed) is accepted on any host, and every other certificate is
//! refused with a clear mismatch error. Without a pin, standard WebPKI verification applies, and
//! `accept_invalid_certs` remains restricted to loopback hosts.

use std::fmt;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use rustls::DigitallySignedStruct;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::net::TcpStream;

use crate::backend::{MailError, MailResult};
use crate::config::{TlsMode, is_loopback};

/// Timeout for [`probe_cert_fingerprint`].
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// SHA-256 digest of a server leaf certificate's DER bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PinSha256(pub [u8; 32]);

impl PinSha256 {
    /// Compute the SHA-256 fingerprint of a DER-encoded leaf certificate.
    #[must_use]
    pub fn from_der(der: &[u8]) -> Self {
        Self(Sha256::digest(der).into())
    }

    /// Parse a SHA-256 certificate pin in hex or base64 form.
    ///
    /// Accepts optional prefixes (`sha256:`, `sha-256:`, `sha256/`, `sha-256/`, `sha256=`,
    /// `SHA256 Fingerprint=`, case-insensitive), 64 hex characters (plain or separated by `:`,
    /// `-`, or spaces), or 32-byte base64 (standard or URL-safe, padded or unpadded).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut s = raw.trim();
        if s.is_empty() {
            return Err("pin is empty".into());
        }
        s = strip_pin_prefix(s).trim();
        if s.is_empty() {
            return Err("pin has no digest after prefix".into());
        }

        // Hex form: 64 hex digits, optionally separated by ':', '-', or whitespace.
        let hex_only: String = s
            .chars()
            .filter(|c| !matches!(c, ':' | '-' | ' ' | '\t'))
            .collect();
        if hex_only.len() == 64 && hex_only.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut out = [0u8; 32];
            hex::decode_to_slice(&hex_only, &mut out)
                .map_err(|e| format!("invalid hex SHA-256 pin: {e}"))?;
            return Ok(Self(out));
        }

        // Base64 form: standard or URL-safe, padded or unpadded (32 bytes = 43 or 44 chars).
        let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&compact)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&compact))
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&compact))
            .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&compact));
        if let Ok(bytes) = decoded {
            if bytes.len() == 32 {
                let mut out = [0u8; 32];
                out.copy_from_slice(&bytes);
                return Ok(Self(out));
            }
            return Err(format!(
                "expected a 32-byte SHA-256 digest, got {} bytes",
                bytes.len()
            ));
        }

        Err(
            "expected a SHA-256 fingerprint as 64 hex characters (with or without colons) or base64"
                .into(),
        )
    }

    /// Canonical colon-separated uppercase hex (`AA:BB:CC:...`, matching `openssl x509 -fingerprint -sha256`).
    #[must_use]
    pub fn to_colon_hex(self) -> String {
        let mut out = String::with_capacity(95);
        for (i, b) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(':');
            }
            use std::fmt::Write as _;
            let _ = write!(out, "{b:02X}");
        }
        out
    }

    /// 64 lowercase hex characters.
    #[must_use]
    pub fn to_hex(self) -> String {
        hex::encode(self.0)
    }

    /// Standard padded base64 (44 characters).
    #[must_use]
    pub fn to_base64(self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.0)
    }

    fn constant_time_eq(self, other: Self) -> bool {
        let mut diff = 0u8;
        for (a, b) in self.0.iter().zip(other.0.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl fmt::Debug for PinSha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PinSha256({})", self.to_colon_hex())
    }
}

impl fmt::Display for PinSha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_colon_hex())
    }
}

fn strip_pin_prefix(s: &str) -> &str {
    let lower = s.to_ascii_lowercase();
    for prefix in [
        "sha256 fingerprint=",
        "sha-256 fingerprint=",
        "sha256:",
        "sha-256:",
        "sha256/",
        "sha-256/",
        "sha256=",
        "sha-256=",
    ] {
        if lower.starts_with(prefix) {
            return &s[prefix.len()..];
        }
    }
    s
}

/// Returned inside `rustls::Error::InvalidCertificate` when a server's certificate does not match
/// the configured `tls.pin_sha256`.
#[derive(Debug)]
struct PinMismatchError {
    expected: PinSha256,
    actual: PinSha256,
}

impl fmt::Display for PinMismatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "certificate pin mismatch: expected SHA-256 {}, server presented {}",
            self.expected.to_colon_hex(),
            self.actual.to_colon_hex()
        )
    }
}

impl std::error::Error for PinMismatchError {}

/// Accepts ONLY the exact leaf certificate whose DER SHA-256 matches `expected`, on any host.
#[derive(Debug)]
struct PinnedCertVerifier {
    expected: PinSha256,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let actual = PinSha256::from_der(end_entity.as_ref());
        if self.expected.constant_time_eq(actual) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::Other(rustls::OtherError(Arc::new(PinMismatchError {
                    expected: self.expected,
                    actual,
                }))),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Accepts any certificate; only ever built for loopback hosts when no pin is set.
#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Records the leaf certificate presented during a probe handshake (never sends credentials).
#[derive(Debug)]
struct CaptureCertVerifier {
    captured: Arc<Mutex<Option<PinSha256>>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for CaptureCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if let Ok(mut slot) = self.captured.lock() {
            *slot = Some(PinSha256::from_der(end_entity.as_ref()));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Build a `rustls::ClientConfig` for IMAP/SMTP/IDLE:
/// - With `pin = Some(p)`: accepts ONLY that exact leaf certificate (self-signed allowed) on any host.
/// - Without a pin and `accept_invalid_certs && is_loopback(host)`: accepts any cert (loopback only).
/// - Otherwise: normal WebPKI root verification.
#[must_use]
pub fn tls_config(
    host: &str,
    accept_invalid_certs: bool,
    pin: Option<PinSha256>,
) -> Arc<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports the default TLS versions");
    let mut config = if let Some(expected) = pin {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedCertVerifier { expected, provider }))
            .with_no_client_auth()
    } else if accept_invalid_certs && is_loopback(host) {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify(provider)))
            .with_no_client_auth()
    } else {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    config.alpn_protocols.clear();
    Arc::new(config)
}

/// Convert `host` (stripping IPv6 brackets) into a `rustls` [`ServerName`].
pub fn server_name(host: &str, proto: &str) -> MailResult<ServerName<'static>> {
    ServerName::try_from(
        host.trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
    )
    .map_err(|e| MailError::Config(format!("{proto} host `{host}`: {e}")))
}

/// Format a TCP connection failure clearly, calling out unreachable local bridges.
#[must_use]
pub fn connect_err(proto: &str, host: &str, port: u16, e: &io::Error) -> MailError {
    match e.kind() {
        io::ErrorKind::ConnectionRefused => {
            if is_loopback(host) {
                MailError::Network(format!(
                    "{proto} server at {host}:{port} is not reachable (connection refused) — \
                     if using Proton Mail Bridge, make sure Bridge is running"
                ))
            } else {
                MailError::Network(format!(
                    "{proto} server at {host}:{port} is not reachable (connection refused)"
                ))
            }
        }
        io::ErrorKind::TimedOut => {
            MailError::Network(format!("{proto} server at {host}:{port} timed out"))
        }
        _ => MailError::Network(format!("{proto} {host}:{port}: {e}")),
    }
}

/// Format a `tokio-rustls` handshake error, surfacing [`PinMismatchError`] cleanly via `Display`.
fn format_tls_err(e: &io::Error) -> String {
    if let Some(rustls::Error::InvalidCertificate(rustls::CertificateError::Other(other))) = e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        && let Some(pin_err) = other.0.downcast_ref::<PinMismatchError>()
    {
        return pin_err.to_string();
    }
    e.to_string()
}

/// Perform a client TLS handshake over `stream` using [`tls_config`].
pub async fn wrap_tls<S>(
    stream: S,
    host: &str,
    port: u16,
    accept_invalid_certs: bool,
    pin: Option<PinSha256>,
    proto: &str,
) -> MailResult<tokio_rustls::client::TlsStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let name = server_name(host, proto)?;
    let connector = tokio_rustls::TlsConnector::from(tls_config(host, accept_invalid_certs, pin));
    connector.connect(name, stream).await.map_err(|e| {
        MailError::Network(format!(
            "{proto} TLS with {host}:{port}: {}",
            format_tls_err(&e)
        ))
    })
}

/// Which protocol to speak before upgrading to TLS when probing a server certificate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProbeProtocol {
    /// IMAP (implicit TLS or `STARTTLS`).
    #[default]
    Imap,
    /// SMTP (implicit TLS or `STARTTLS`).
    Smtp,
}

/// The leaf certificate fingerprint presented by a mail server (`mail_cert_fingerprint` RPC).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CertFingerprint {
    /// `host:port` that was probed.
    pub server: String,
    /// SHA-256 of the leaf certificate DER bytes in colon-separated uppercase hex.
    pub sha256: String,
}

/// Connect to `host:port` (implicit TLS or STARTTLS), read the presented leaf certificate's
/// SHA-256 fingerprint, and disconnect immediately without sending credentials.
pub async fn probe_cert_fingerprint(
    host: &str,
    port: u16,
    tls: TlsMode,
    protocol: ProbeProtocol,
) -> MailResult<CertFingerprint> {
    let host = host.trim();
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err(MailError::Config("host is empty or malformed".into()));
    }
    if port == 0 {
        return Err(MailError::Config("port must be 1-65535".into()));
    }
    if tls == TlsMode::None {
        return Err(MailError::Config(
            "cannot fetch a certificate fingerprint when TLS is set to none".into(),
        ));
    }
    let proto = match protocol {
        ProbeProtocol::Imap => "IMAP",
        ProbeProtocol::Smtp => "SMTP",
    };
    let name = server_name(host, proto)?;
    let fut = async {
        let tcp = TcpStream::connect((host, port))
            .await
            .map_err(|e| connect_err(proto, host, port, &e))?;
        let _ = tcp.set_nodelay(true);
        let tcp = match tls {
            TlsMode::Tls => tcp,
            TlsMode::Starttls => match protocol {
                ProbeProtocol::Imap => imap_starttls_preamble(tcp, host, port).await?,
                ProbeProtocol::Smtp => smtp_starttls_preamble(tcp, host, port).await?,
            },
            TlsMode::None => unreachable!(),
        };
        let captured = Arc::new(Mutex::new(None));
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .expect("aws-lc-rs supports the default TLS versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(CaptureCertVerifier {
                captured: captured.clone(),
                provider,
            }))
            .with_no_client_auth();
        cfg.alpn_protocols.clear();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
        let _tls_stream = connector
            .connect(name, tcp)
            .await
            .map_err(|e| MailError::Network(format!("{proto} TLS with {host}:{port}: {e}")))?;
        let pin = captured.lock().ok().and_then(|g| *g).ok_or_else(|| {
            MailError::Protocol(format!("{host}:{port} presented no certificate"))
        })?;
        Ok(CertFingerprint {
            server: format!("{host}:{port}"),
            sha256: pin.to_colon_hex(),
        })
    };
    tokio::time::timeout(PROBE_TIMEOUT, fut)
        .await
        .map_err(|_| {
            MailError::Network(format!(
                "timed out reading certificate from {host}:{port} after {}s",
                PROBE_TIMEOUT.as_secs()
            ))
        })?
}

async fn read_line_bounded(r: &mut BufReader<TcpStream>, what: &str) -> MailResult<String> {
    let mut line = String::new();
    let n = r
        .read_line(&mut line)
        .await
        .map_err(|e| MailError::Network(format!("{what}: {e}")))?;
    if n == 0 {
        return Err(MailError::Network(format!("{what}: connection closed")));
    }
    Ok(line)
}

async fn imap_starttls_preamble(tcp: TcpStream, host: &str, port: u16) -> MailResult<TcpStream> {
    let mut r = BufReader::new(tcp);
    let greeting = read_line_bounded(&mut r, &format!("IMAP {host}:{port}")).await?;
    if !greeting.starts_with("* OK") && !greeting.starts_with("* PREAUTH") {
        return Err(MailError::Protocol(format!(
            "IMAP {host}:{port} refused the connection: {}",
            greeting.trim()
        )));
    }
    r.get_mut()
        .write_all(b"p1 STARTTLS\r\n")
        .await
        .map_err(|e| MailError::Network(format!("IMAP {host}:{port}: {e}")))?;
    r.get_mut()
        .flush()
        .await
        .map_err(|e| MailError::Network(format!("IMAP {host}:{port}: {e}")))?;
    loop {
        let line = read_line_bounded(&mut r, &format!("IMAP STARTTLS {host}:{port}")).await?;
        if let Some(rest) = line.strip_prefix("p1 ") {
            if rest.to_ascii_uppercase().starts_with("OK") {
                break;
            }
            return Err(MailError::Network(format!(
                "STARTTLS refused by {host}:{port}: {}",
                rest.trim()
            )));
        }
    }
    if !r.buffer().is_empty() {
        return Err(MailError::Protocol(
            "unexpected data after IMAP STARTTLS reply".into(),
        ));
    }
    Ok(r.into_inner())
}

/// Run the plaintext SMTP greeting -> EHLO -> STARTTLS sequence and return the raw TCP stream
/// ready for a TLS handshake. Rejects trailing buffered bytes to prevent STARTTLS injection.
pub(crate) async fn smtp_starttls_preamble(
    tcp: TcpStream,
    host: &str,
    port: u16,
) -> MailResult<TcpStream> {
    let mut r = BufReader::new(tcp);
    let greet = read_smtp_reply(&mut r, &format!("SMTP {host}:{port}")).await?;
    if !greet.code.starts_with('2') {
        return Err(MailError::Protocol(format!(
            "SMTP {host}:{port} refused the connection: {}",
            greet.text
        )));
    }
    r.get_mut()
        .write_all(b"EHLO [127.0.0.1]\r\n")
        .await
        .map_err(|e| MailError::Network(format!("SMTP {host}:{port}: {e}")))?;
    r.get_mut()
        .flush()
        .await
        .map_err(|e| MailError::Network(format!("SMTP {host}:{port}: {e}")))?;
    let ehlo = read_smtp_reply(&mut r, &format!("SMTP EHLO {host}:{port}")).await?;
    if !ehlo.code.starts_with('2') {
        return Err(MailError::Protocol(format!(
            "SMTP {host}:{port} EHLO failed: {}",
            ehlo.text
        )));
    }
    let has_starttls = ehlo.lines.iter().any(|l| {
        l.get(4..)
            .is_some_and(|rest| rest.trim().eq_ignore_ascii_case("STARTTLS"))
    });
    if !has_starttls {
        return Err(MailError::Network(format!(
            "SMTP {host}:{port} does not advertise STARTTLS"
        )));
    }
    r.get_mut()
        .write_all(b"STARTTLS\r\n")
        .await
        .map_err(|e| MailError::Network(format!("SMTP {host}:{port}: {e}")))?;
    r.get_mut()
        .flush()
        .await
        .map_err(|e| MailError::Network(format!("SMTP {host}:{port}: {e}")))?;
    let reply = read_smtp_reply(&mut r, &format!("SMTP STARTTLS {host}:{port}")).await?;
    if !reply.code.starts_with('2') {
        return Err(MailError::Network(format!(
            "STARTTLS refused by SMTP {host}:{port}: {}",
            reply.text
        )));
    }
    if !r.buffer().is_empty() {
        return Err(MailError::Protocol(
            "unexpected data after SMTP STARTTLS reply".into(),
        ));
    }
    Ok(r.into_inner())
}

struct SmtpReply {
    code: String,
    lines: Vec<String>,
    text: String,
}

async fn read_smtp_reply(r: &mut BufReader<TcpStream>, what: &str) -> MailResult<SmtpReply> {
    let mut lines = Vec::new();
    for _ in 0..64 {
        let line = read_line_bounded(r, what).await?;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() < 3 || !trimmed.as_bytes()[..3].iter().all(u8::is_ascii_digit) {
            return Err(MailError::Protocol(format!(
                "{what}: malformed SMTP reply `{trimmed}`"
            )));
        }
        let code = trimmed[..3].to_owned();
        lines.push(trimmed.to_owned());
        if trimmed.as_bytes().get(3) != Some(&b'-') {
            return Ok(SmtpReply {
                code,
                text: lines.join(" / "),
                lines,
            });
        }
    }
    Err(MailError::Protocol(format!(
        "{what}: SMTP reply had too many continuation lines"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_base64_pins() {
        let der = b"example certificate der bytes";
        let expected = PinSha256::from_der(der);
        let plain_hex = expected.to_hex();
        let colon_hex = expected.to_colon_hex();
        let dash_hex = colon_hex.replace(':', "-").to_ascii_lowercase();
        let space_hex = colon_hex.replace(':', " ");
        let b64 = expected.to_base64();
        let b64_no_pad = b64.trim_end_matches('=').to_owned();
        let b64_url = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(expected.0);

        for form in [
            plain_hex.clone(),
            plain_hex.to_ascii_uppercase(),
            colon_hex.clone(),
            dash_hex,
            space_hex,
            format!("sha256:{plain_hex}"),
            format!("SHA-256:{colon_hex}"),
            format!("SHA256 Fingerprint={colon_hex}"),
            b64.clone(),
            b64_no_pad,
            b64_url,
            format!("sha256/{b64}"),
            format!("SHA-256/{b64}"),
            format!("  sha256:{colon_hex}  "),
        ] {
            assert_eq!(
                PinSha256::parse(&form).unwrap_or_else(|e| panic!("failed on `{form}`: {e}")),
                expected,
                "form `{form}`"
            );
        }

        for bad in [
            "",
            "   ",
            "sha256:",
            "deadbeef",
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
            "not-a-valid-pin",
            "AAAA",
        ] {
            assert!(PinSha256::parse(bad).is_err(), "accepted bad pin `{bad}`");
        }
    }
}
