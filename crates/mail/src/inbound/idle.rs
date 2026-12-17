//! IMAP IDLE (RFC 2177) as a push waker: a separate, read-only connection that `EXAMINE`s
//! `INBOX` and waits for `* <n> EXISTS`. Messages themselves are read through the IMAP backend
//! ([`crate::MailBackend::changes`]); this connection only says "look now". A server without
//! `IDLE` answers [`MailError::Unsupported`] and the watcher polls.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use tokio::io::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::backend::{MailError, MailResult};
use crate::config::{AccountConfig, AuthKind, TlsMode, is_loopback};

/// RFC 2177: re-issue IDLE before the server's 30-minute inactivity logout.
const REIDLE: Duration = Duration::from_secs(25 * 60);
/// Connect, greeting, login and each command answer must come within this.
const STEP: Duration = Duration::from_secs(30);
/// Longest server line accepted (literals included).
const MAX_LINE: usize = 64 * 1024;

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

struct Conn {
    io: BufReader<Box<dyn Io>>,
    tag: u32,
}

fn net(what: &str, e: impl std::fmt::Display) -> MailError {
    MailError::Network(format!("IMAP {what}: {e}"))
}

impl Conn {
    async fn line(&mut self) -> MailResult<String> {
        let mut out = Vec::new();
        loop {
            let mut part = Vec::new();
            let n = (&mut self.io)
                .take((MAX_LINE + 2 - out.len().min(MAX_LINE)) as u64)
                .read_until(b'\n', &mut part)
                .await
                .map_err(|e| net("read", e))?;
            if n == 0 {
                return Err(net("read", "connection closed"));
            }
            if !part.ends_with(b"\n") {
                return Err(MailError::Protocol("IMAP line too long".into()));
            }
            out.extend_from_slice(&part);
            // A line ending in `{n}` carries n literal bytes, then the line continues.
            let trimmed = out.trim_ascii_end();
            let literal = trimmed
                .strip_suffix(b"}")
                .and_then(|t| t.iter().rposition(|&b| b == b'{').map(|i| &t[i + 1..]))
                .and_then(|n| {
                    std::str::from_utf8(n)
                        .ok()?
                        .trim_end_matches('+')
                        .parse::<usize>()
                        .ok()
                });
            match literal {
                Some(len) if out.len() + len <= MAX_LINE => {
                    let mut buf = vec![0; len];
                    self.io
                        .read_exact(&mut buf)
                        .await
                        .map_err(|e| net("read", e))?;
                    out.extend_from_slice(&buf);
                }
                Some(_) => return Err(MailError::Protocol("IMAP literal too long".into())),
                None => return Ok(String::from_utf8_lossy(&out).trim_end().to_owned()),
            }
        }
    }

    async fn send(&mut self, raw: &[u8]) -> MailResult<()> {
        let w = self.io.get_mut();
        w.write_all(raw).await.map_err(|e| net("write", e))?;
        w.flush().await.map_err(|e| net("write", e))
    }

    /// Send `cmd` under a fresh tag; collect untagged lines until the tagged answer.
    async fn command(&mut self, cmd: &str) -> MailResult<Vec<String>> {
        self.tag += 1;
        let tag = format!("w{}", self.tag);
        self.send(format!("{tag} {cmd}\r\n").as_bytes()).await?;
        self.until_tagged(&tag).await
    }

    async fn until_tagged(&mut self, tag: &str) -> MailResult<Vec<String>> {
        let mut lines = Vec::new();
        loop {
            let l = tokio::time::timeout(STEP, self.line())
                .await
                .map_err(|_| net("answer", "timed out"))??;
            if let Some(rest) = l.strip_prefix(tag).and_then(|r| r.strip_prefix(' ')) {
                let status = rest.split(' ').next().unwrap_or("").to_ascii_uppercase();
                return match status.as_str() {
                    "OK" => {
                        lines.push(l);
                        Ok(lines)
                    }
                    _ if rest.to_ascii_uppercase().contains("AUTHENTICATIONFAILED") => {
                        Err(MailError::Auth("IMAP sign-in refused".into()))
                    }
                    _ => Err(MailError::Protocol(format!(
                        "IMAP: {}",
                        crate::inbound::preview::clean(rest, 200)
                    ))),
                };
            }
            if l.starts_with("+ ") || l == "+" {
                return Err(MailError::Protocol("IMAP: unexpected continuation".into()));
            }
            lines.push(l);
        }
    }
}

/// `"..."` with `\` and `"` escaped, or `None` when `s` needs a literal.
fn quoted(s: &str) -> Option<String> {
    if s.bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || b >= 0x80)
    {
        return None;
    }
    Some(format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn has_idle(lines: &[String]) -> bool {
    lines.iter().any(|l| {
        let u = l.to_ascii_uppercase();
        u.contains("CAPABILITY") && u.split([' ', ']']).any(|w| w == "IDLE")
    })
}

/// `* <n> EXISTS`: the mailbox grew.
fn is_exists(line: &str) -> bool {
    let mut w = line.split(' ');
    w.next() == Some("*")
        && w.next().is_some_and(|n| n.parse::<u64>().is_ok())
        && w.next().is_some_and(|k| k.eq_ignore_ascii_case("EXISTS"))
}

mod tls {
    use std::sync::Arc;

    use rustls::DigitallySignedStruct;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};

    /// Loopback-only (`accept_invalid_certs`, validated by config): Proton Bridge's self-signed cert.
    #[derive(Debug)]
    pub(super) struct AnyCert(pub(super) Arc<rustls::crypto::CryptoProvider>);

    impl ServerCertVerifier for AnyCert {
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
            m: &[u8],
            c: &CertificateDer<'_>,
            d: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(
                m,
                c,
                d,
                &self.0.signature_verification_algorithms,
            )
        }
        fn verify_tls13_signature(
            &self,
            m: &[u8],
            c: &CertificateDer<'_>,
            d: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(
                m,
                c,
                d,
                &self.0.signature_verification_algorithms,
            )
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }
}

async fn wrap_tls(tcp: Box<dyn Io>, host: &str, accept_invalid: bool) -> MailResult<Box<dyn Io>> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| net("TLS", e))?;
    let config = if accept_invalid && is_loopback(host) {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(tls::AnyCert(provider)))
            .with_no_client_auth()
    } else {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    let name = rustls::pki_types::ServerName::try_from(
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
    )
    .map_err(|e| net("TLS name", e))?;
    let stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .map_err(|e| net("TLS", e))?;
    Ok(Box::new(stream))
}

/// Connect, sign in and `EXAMINE INBOX`; [`MailError::Unsupported`] when there is no IDLE.
async fn open(account: &AccountConfig, password: &str) -> MailResult<Conn> {
    let imap = account
        .imap
        .as_ref()
        .ok_or_else(|| MailError::Config("kind imap needs an `imap:` block".into()))?;
    let tcp = tokio::time::timeout(STEP, TcpStream::connect((imap.host.as_str(), imap.port)))
        .await
        .map_err(|_| net("connect", "timed out"))?
        .map_err(|e| net("connect", e))?;
    let _ = tcp.set_nodelay(true);
    let mut stream: Box<dyn Io> = Box::new(tcp);
    if imap.tls == TlsMode::Tls {
        stream = wrap_tls(stream, &imap.host, imap.accept_invalid_certs).await?;
    }
    let mut c = Conn {
        io: BufReader::new(stream),
        tag: 0,
    };
    let greeting = tokio::time::timeout(STEP, c.line())
        .await
        .map_err(|_| net("greeting", "timed out"))??;
    if !greeting.starts_with("* OK") && !greeting.starts_with("* PREAUTH") {
        return Err(MailError::Protocol(
            "IMAP server refused the connection".into(),
        ));
    }
    if imap.tls == TlsMode::Starttls {
        c.command("STARTTLS").await?;
        let plain = c.io.into_inner();
        c.io = BufReader::new(wrap_tls(plain, &imap.host, imap.accept_invalid_certs).await?);
    }
    if !greeting.starts_with("* PREAUTH") {
        match account.auth {
            AuthKind::Basic => match (quoted(account.login()), quoted(password)) {
                (Some(u), Some(p)) => {
                    c.command(&format!("LOGIN {u} {p}")).await?;
                }
                _ => {
                    // AUTHENTICATE PLAIN carries any bytes.
                    let ir = base64::engine::general_purpose::STANDARD
                        .encode(format!("\0{}\0{password}", account.login()));
                    c.command(&format!("AUTHENTICATE PLAIN {ir}")).await?;
                }
            },
            AuthKind::Bearer => {
                let ir = base64::engine::general_purpose::STANDARD.encode(format!(
                    "user={}\x01auth=Bearer {password}\x01\x01",
                    account.login()
                ));
                c.command(&format!("AUTHENTICATE XOAUTH2 {ir}")).await?;
            }
        }
    }
    let caps = c.command("CAPABILITY").await?;
    if !has_idle(&caps) {
        let _ = c.command("LOGOUT").await;
        return Err(MailError::Unsupported(
            "the IMAP server does not advertise IDLE".into(),
        ));
    }
    c.command("EXAMINE INBOX").await?;
    Ok(c)
}

/// One IDLE connection: returns when the server hangs up; errors on failure.
pub(super) async fn run(
    account: &AccountConfig,
    password: &str,
    wake: &mpsc::Sender<()>,
    attempt: &mut u32,
    stop: &CancellationToken,
) -> MailResult<()> {
    let mut c = open(account, password).await?;
    *attempt = 0;
    tracing::debug!(target: "mail", account = %account.name, "IMAP IDLE connected");
    let _ = wake.try_send(());
    loop {
        c.tag += 1;
        let tag = format!("w{}", c.tag);
        c.send(format!("{tag} IDLE\r\n").as_bytes()).await?;
        loop {
            let l = tokio::time::timeout(STEP, c.line())
                .await
                .map_err(|_| net("IDLE", "timed out"))??;
            if l.starts_with('+') {
                break;
            }
            if l.starts_with(&tag) {
                return Err(MailError::Protocol("IMAP refused IDLE".into()));
            }
        }
        let until = tokio::time::Instant::now() + REIDLE;
        loop {
            let next = tokio::select! {
                () = stop.cancelled() => {
                    let _ = c.send(b"DONE\r\n").await;
                    let _ = tokio::time::timeout(Duration::from_secs(2), c.until_tagged(&tag)).await;
                    let _ = tokio::time::timeout(Duration::from_secs(2), c.command("LOGOUT")).await;
                    return Ok(());
                }
                l = tokio::time::timeout_at(until, c.line()) => l,
            };
            match next {
                Ok(Ok(l)) if is_exists(&l) => {
                    let _ = wake.try_send(());
                }
                Ok(Ok(l)) if l.starts_with("* BYE") => return Ok(()),
                Ok(Ok(_)) => {}
                Ok(Err(e)) => return Err(e),
                Err(_) => break,
            }
        }
        c.send(b"DONE\r\n").await?;
        c.until_tagged(&tag).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_idle_needs() {
        assert!(is_exists("* 23 EXISTS"));
        assert!(is_exists("* 1 exists"));
        assert!(!is_exists("* 23 EXPUNGE"));
        assert!(!is_exists("* OK still here"));
        assert!(has_idle(&[
            "* CAPABILITY IMAP4rev1 LITERAL+ IDLE NAMESPACE".into()
        ]));
        assert!(has_idle(&["w1 OK [CAPABILITY IMAP4rev1 IDLE] done".into()]));
        assert!(!has_idle(&["* CAPABILITY IMAP4rev1 IDLEX".into()]));
        assert_eq!(quoted(r#"a"b\c"#).as_deref(), Some(r#""a\"b\\c""#));
        assert_eq!(quoted("pässword"), None);
        assert_eq!(quoted("a\r\nb"), None);
    }

    /// A scripted server: greeting, LOGIN, CAPABILITY with IDLE, EXAMINE, IDLE, then EXISTS.
    #[tokio::test]
    async fn idle_wakes_on_exists_and_stops_cleanly() {
        use tokio::io::AsyncWriteExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut r = BufReader::new(r);
            w.write_all(b"* OK ready\r\n").await.unwrap();
            let mut seen = Vec::new();
            loop {
                let mut l = String::new();
                if r.read_line(&mut l).await.unwrap() == 0 {
                    break;
                }
                let l = l.trim_end().to_owned();
                seen.push(l.clone());
                let (tag, cmd) = l.split_once(' ').unwrap_or((&l, ""));
                let reply = match cmd.split(' ').next().unwrap_or("") {
                    "LOGIN" => format!("{tag} OK logged in\r\n"),
                    "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK done\r\n"),
                    "EXAMINE" => format!(
                        "* 3 EXISTS\r\n* FLAGS {{4}}\r\n(\\x)\r\n{tag} OK [READ-ONLY] done\r\n"
                    ),
                    "IDLE" => "+ idling\r\n* 4 EXISTS\r\n".to_owned(),
                    "LOGOUT" => format!("* BYE\r\n{tag} OK bye\r\n"),
                    _ if l == "DONE" => "w4 OK idle done\r\n".to_owned(),
                    _ => format!("{tag} BAD what\r\n"),
                };
                w.write_all(reply.as_bytes()).await.unwrap();
            }
            seen
        });
        let account: AccountConfig = serde_yaml::from_str(&format!(
            "name: p\naddress: me@x.y\nkind: imap\npassword: \"{{{{secret:p}}}}\"\n\
             imap: {{ host: 127.0.0.1, port: {port}, tls: none }}\n\
             smtp: {{ host: 127.0.0.1, port: 1, tls: none }}\n"
        ))
        .unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        let stop = CancellationToken::new();
        let mut attempt = 3;
        let fut = {
            let stop = stop.clone();
            async move {
                run(&account, "pw\"x", &tx, &mut attempt, &stop)
                    .await
                    .map(|()| attempt)
            }
        };
        let task = tokio::spawn(fut);
        // The catch-up wake on connect, then the EXISTS one.
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        stop.cancel();
        assert_eq!(task.await.unwrap().unwrap(), 0);
        let seen = server.await.unwrap();
        assert_eq!(seen[0], r#"w1 LOGIN "me@x.y" "pw\"x""#);
        assert!(seen.iter().any(|l| l == "w3 EXAMINE INBOX"));
        assert!(seen.iter().any(|l| l == "w4 IDLE"));
        assert!(seen.iter().any(|l| l == "DONE"));
    }
}
