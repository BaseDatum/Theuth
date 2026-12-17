//! IMAP transport: TCP + TLS/STARTTLS, sign-in, capabilities, and a small connection pool.
//!
//! A [`Lease`] is returned to the pool only by [`Lease::finish`] when the operation ended
//! cleanly; a lease dropped mid-command (error, timeout, cancellation) closes its connection,
//! so a half-read response can never leak into the next caller. Idle connections older than
//! [`IDLE_CHECK`] are probed with `NOOP` and replaced when dead.

use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_imap::types::Mailbox;
use async_imap::{Client, Session};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::backend::{MailError, MailResult};
use crate::config::{TlsMode, is_loopback};

/// TCP connect + TLS handshake + greeting + LOGIN.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// One backend operation (several IMAP commands).
pub(crate) const OP_TIMEOUT: Duration = Duration::from_secs(120);
/// Idle connections older than this are `NOOP`-checked before reuse.
const IDLE_CHECK: Duration = Duration::from_secs(60);
/// Concurrent connections per account (Gmail allows 15, Bridge is happy with a few).
const MAX_CONNECTIONS: usize = 3;

/// Plain TCP or TLS over TCP, as one stream type for `async-imap`.
#[derive(Debug)]
pub(crate) enum Stream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

pub(crate) type ImapSession = Session<Stream>;

/// What the server can do, read once after sign-in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Caps {
    pub mv: bool,
    pub uidplus: bool,
    pub condstore: bool,
    /// `ENABLE QRESYNC` succeeded on every pooled connection.
    pub qresync: bool,
    pub special_use: bool,
    /// Gmail (`X-GM-EXT-1`): `X-GM-RAW` search, Sent copies made by the server.
    pub gmail: bool,
    /// `LITERAL+` / `LITERAL-`: non-synchronising literals for UTF-8 search strings.
    pub literal_plus: bool,
}

/// Where and how to sign in.
#[derive(Clone)]
pub(crate) struct Endpoint {
    pub host: String,
    pub port: u16,
    pub tls: TlsMode,
    pub accept_invalid_certs: bool,
    pub login: String,
    pub password: String,
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

impl Endpoint {
    pub fn server(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// Map an `async-imap` error. Anything but a tagged `NO`/`BAD` means the connection is unusable.
pub(crate) fn imap_err(e: async_imap::error::Error) -> MailError {
    use async_imap::error::Error as E;
    match e {
        E::Io(e) => MailError::Network(e.to_string()),
        E::ConnectionLost => MailError::Network("the IMAP connection was closed".into()),
        E::No(m) if m.contains("AUTHENTICATIONFAILED") => MailError::Auth(m),
        E::No(m) | E::Bad(m) => MailError::Protocol(m),
        E::Validate(v) => MailError::Other(format!("not allowed in an IMAP string: {v}")),
        other => MailError::Protocol(other.to_string()),
    }
}

/// rustls client config: webpki roots, or no verification (loopback only, Proton Bridge).
pub(crate) fn tls_config(host: &str, accept_invalid_certs: bool) -> Arc<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports the default TLS versions");
    let mut config = if accept_invalid_certs && is_loopback(host) {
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

/// Accepts any certificate; only ever built for loopback hosts.
#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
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
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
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

async fn tls_wrap(ep: &Endpoint, tcp: TcpStream) -> MailResult<Stream> {
    let name = ServerName::try_from(
        ep.host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
    )
    .map_err(|e| MailError::Config(format!("imap.host `{}`: {e}", ep.host)))?;
    let connector = tokio_rustls::TlsConnector::from(tls_config(&ep.host, ep.accept_invalid_certs));
    let tls = connector
        .connect(name, tcp)
        .await
        .map_err(|e| MailError::Network(format!("TLS with {}: {e}", ep.server())))?;
    Ok(Stream::Tls(Box::new(tls)))
}

/// Read the server greeting; `* BYE` or EOF is a network error.
async fn greeting(client: &mut Client<Stream>) -> MailResult<()> {
    match client.read_response().await {
        Ok(Some(r)) => {
            if let async_imap::imap_proto::Response::Data {
                status: async_imap::imap_proto::Status::Bye,
                ..
            } = r.parsed()
            {
                return Err(MailError::Network(
                    "the IMAP server refused the connection (BYE)".into(),
                ));
            }
            Ok(())
        }
        Ok(None) => Err(MailError::Network(
            "the IMAP server closed the connection".into(),
        )),
        Err(e) => Err(MailError::Network(e.to_string())),
    }
}

async fn open_inner(ep: &Endpoint) -> MailResult<(ImapSession, Caps)> {
    let tcp = TcpStream::connect((ep.host.as_str(), ep.port))
        .await
        .map_err(|e| MailError::Network(format!("{}: {e}", ep.server())))?;
    let _ = tcp.set_nodelay(true);
    let client = match ep.tls {
        TlsMode::Tls => {
            let mut c = Client::new(tls_wrap(ep, tcp).await?);
            greeting(&mut c).await?;
            c
        }
        TlsMode::Starttls => {
            let mut plain = Client::new(Stream::Plain(tcp));
            greeting(&mut plain).await?;
            plain
                .run_command_and_check_ok("STARTTLS", None)
                .await
                .map_err(|e| {
                    MailError::Network(format!("STARTTLS refused by {}: {e}", ep.server()))
                })?;
            let Stream::Plain(tcp) = plain.into_inner() else {
                unreachable!("STARTTLS starts from a plain stream")
            };
            Client::new(tls_wrap(ep, tcp).await?)
        }
        TlsMode::None => {
            let mut c = Client::new(Stream::Plain(tcp));
            greeting(&mut c).await?;
            c
        }
    };
    // `login` borrows nothing from `client` on failure we need; keep the original for logout.
    let mut session = match client.login(&ep.login, &ep.password).await {
        Ok(s) => s,
        Err((e, _)) => {
            return Err(match e {
                async_imap::error::Error::No(m) => MailError::Auth(m),
                other => imap_err(other),
            });
        }
    };
    let caps = session.capabilities().await.map_err(imap_err)?;
    let has = |c: &str| caps.has_str(c);
    let mut out = Caps {
        mv: has("MOVE"),
        uidplus: has("UIDPLUS"),
        condstore: has("CONDSTORE") || has("QRESYNC"),
        qresync: false,
        special_use: has("SPECIAL-USE") || has("XLIST"),
        gmail: has("X-GM-EXT-1"),
        literal_plus: has("LITERAL+") || has("LITERAL-"),
    };
    if has("QRESYNC") && has("ENABLE") {
        out.qresync = session
            .run_command_and_check_ok("ENABLE QRESYNC")
            .await
            .is_ok();
    }
    Ok((session, out))
}

/// Connect and sign in, bounded by [`CONNECT_TIMEOUT`].
pub(crate) async fn open(ep: &Endpoint) -> MailResult<(ImapSession, Caps)> {
    match tokio::time::timeout(CONNECT_TIMEOUT, open_inner(ep)).await {
        Ok(r) => r,
        Err(_) => Err(MailError::Network(format!(
            "timed out connecting to {} after {}s",
            ep.server(),
            CONNECT_TIMEOUT.as_secs()
        ))),
    }
}

/// A pooled, signed-in connection.
pub(crate) struct Conn {
    pub session: ImapSession,
    /// The mailbox (wire name) selected on this connection, with what `SELECT` said.
    pub selected: Option<(String, Mailbox)>,
    last_used: Instant,
}

impl Conn {
    /// `SELECT` `wire` unless it already is (or `fresh`, to re-read UIDNEXT/HIGHESTMODSEQ).
    pub async fn select(
        &mut self,
        wire: &str,
        fresh: bool,
        condstore: bool,
    ) -> MailResult<Mailbox> {
        if !fresh
            && let Some((name, mb)) = &self.selected
            && name == wire
        {
            return Ok(mb.clone());
        }
        self.selected = None;
        let mb = if condstore {
            self.session.select_condstore(wire).await
        } else {
            self.session.select(wire).await
        }
        .map_err(|e| match e {
            async_imap::error::Error::No(m) => {
                MailError::NotFound(format!("mailbox `{wire}`: {m}"))
            }
            other => imap_err(other),
        })?;
        self.selected = Some((wire.to_owned(), mb.clone()));
        Ok(mb)
    }

    /// `APPEND` `bytes` to `wire` with `flags` (`(\Seen)`); the new message's
    /// `(uidvalidity, uid)` when the server answers `APPENDUID` (UIDPLUS). `async-imap`'s own
    /// `append` drops that response code.
    pub async fn append(
        &mut self,
        wire: &str,
        flags: &str,
        bytes: &[u8],
    ) -> MailResult<Option<(u32, u32)>> {
        use async_imap::imap_proto::rfc4315::UidSetMember;
        use async_imap::imap_proto::{Response, ResponseCode, Status};
        use tokio::io::AsyncWriteExt as _;
        let refused = |m: String| MailError::Protocol(format!("APPEND to {wire} refused: {m}"));
        let tag = self
            .session
            .run_command(format!(
                "APPEND {} {flags} {{{}}}",
                super::parse::quote(wire),
                bytes.len()
            ))
            .await
            .map_err(imap_err)?;
        loop {
            let r = self
                .session
                .read_response()
                .await
                .map_err(|e| MailError::Network(e.to_string()))?;
            let r = r.ok_or_else(|| MailError::Network("the IMAP connection was closed".into()))?;
            match r.parsed() {
                Response::Continue(_) => break,
                Response::Done {
                    tag: t, outcome, ..
                } if *t == tag => {
                    return Err(refused(
                        outcome.information.as_deref().unwrap_or("").to_owned(),
                    ));
                }
                _ => {}
            }
        }
        let stream = self.session.get_mut();
        let io = |e: io::Error| MailError::Network(e.to_string());
        stream.write_all(bytes).await.map_err(io)?;
        stream.write_all(b"\r\n").await.map_err(io)?;
        stream.flush().await.map_err(io)?;
        loop {
            let r = self
                .session
                .read_response()
                .await
                .map_err(|e| MailError::Network(e.to_string()))?;
            let r = r.ok_or_else(|| MailError::Network("the IMAP connection was closed".into()))?;
            if let Response::Done {
                tag: t,
                status,
                outcome,
            } = r.parsed()
                && *t == tag
            {
                if *status != Status::Ok {
                    return Err(refused(
                        outcome.information.as_deref().unwrap_or("").to_owned(),
                    ));
                }
                return Ok(match &outcome.code {
                    Some(ResponseCode::AppendUid(uidvalidity, uids)) => {
                        uids.first().map(|m| match m {
                            UidSetMember::Uid(u) => (*uidvalidity, *u),
                            UidSetMember::UidRange(r) => (*uidvalidity, *r.start()),
                        })
                    }
                    _ => None,
                });
            }
        }
    }

    /// Forget what the server pushed between commands (flag updates of our own STOREs, ...).
    pub fn drain_unsolicited(&mut self) -> Vec<async_imap::types::UnsolicitedResponse> {
        let mut out = Vec::new();
        while let Ok(r) = self.session.unsolicited_responses.try_recv() {
            out.push(r);
        }
        out
    }
}

/// The per-account pool.
pub(crate) struct Pool {
    endpoint: Endpoint,
    idle: parking_lot::Mutex<Vec<Conn>>,
    permits: Arc<Semaphore>,
    caps: parking_lot::Mutex<Caps>,
}

impl Pool {
    /// A pool seeded with an already signed-in session.
    pub fn new(endpoint: Endpoint, first: ImapSession, caps: Caps) -> Self {
        Self {
            endpoint,
            idle: parking_lot::Mutex::new(vec![Conn {
                session: first,
                selected: None,
                last_used: Instant::now(),
            }]),
            permits: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            caps: parking_lot::Mutex::new(caps),
        }
    }

    pub fn caps(&self) -> Caps {
        self.caps.lock().clone()
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// A working connection: a healthy idle one, or a fresh sign-in.
    pub async fn lease(&self) -> MailResult<Lease<'_>> {
        let permit = self
            .permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| MailError::Other("mail connection pool closed".into()))?;
        loop {
            let next = self.idle.lock().pop();
            let Some(mut conn) = next else { break };
            if conn.last_used.elapsed() < IDLE_CHECK {
                return Ok(Lease::new(self, conn, permit));
            }
            let alive = tokio::time::timeout(Duration::from_secs(10), conn.session.noop())
                .await
                .is_ok_and(|r| r.is_ok());
            if alive {
                return Ok(Lease::new(self, conn, permit));
            }
            tracing::debug!(target: "mail", server = %self.endpoint.server(), "dropping a dead idle IMAP connection");
        }
        let (session, caps) = open(&self.endpoint).await?;
        {
            // A server can lose QRESYNC after an upgrade; the weakest connection decides.
            let mut known = self.caps.lock();
            known.qresync &= caps.qresync;
        }
        Ok(Lease::new(
            self,
            Conn {
                session,
                selected: None,
                last_used: Instant::now(),
            },
            permit,
        ))
    }
}

/// A connection on loan from the [`Pool`].
pub(crate) struct Lease<'p> {
    pool: &'p Pool,
    conn: Option<Conn>,
    _permit: OwnedSemaphorePermit,
}

impl<'p> Lease<'p> {
    fn new(pool: &'p Pool, conn: Conn, permit: OwnedSemaphorePermit) -> Self {
        Self {
            pool,
            conn: Some(conn),
            _permit: permit,
        }
    }

    pub fn conn(&mut self) -> &mut Conn {
        self.conn
            .as_mut()
            .expect("lease holds a connection until finish")
    }

    /// End an operation run under [`OP_TIMEOUT`]: keep the connection when the outcome says it
    /// is still in sync (success, not-found, config), drop it otherwise.
    pub fn finish<T>(
        mut self,
        r: Result<MailResult<T>, tokio::time::error::Elapsed>,
    ) -> MailResult<T> {
        let r = r.unwrap_or_else(|_| {
            Err(MailError::Network(format!(
                "the IMAP server did not answer within {}s",
                OP_TIMEOUT.as_secs()
            )))
        });
        let reusable = !matches!(r, Err(MailError::Network(_) | MailError::Protocol(_)));
        if reusable && let Some(mut c) = self.conn.take() {
            c.drain_unsolicited();
            c.last_used = Instant::now();
            self.pool.idle.lock().push(c);
        }
        r
    }
}
