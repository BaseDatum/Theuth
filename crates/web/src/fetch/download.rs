//! [`download`]: one public HTTPS file streamed to disk (design doc 199 D16, P3).
//!
//! Unlike [`Fetcher`](super::Fetcher) this lane is always public-only (never
//! the LAN twin, whatever `tools::egress` grants the turn), HTTPS-only on every
//! hop, has no whole-request timeout and never buffers the body. One timer
//! runs per download: `min(deadline, last progress + idle_timeout)`, armed
//! while awaiting each hop's headers and between body frames. No resume: a
//! failed download leaves nothing behind and restarts from zero.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, Instant};

use futures::StreamExt;
use tokio::io::AsyncWriteExt;
use tokio::time::Sleep;
use tools::CancellationToken;
use url::Url;

use super::ssrf::{self, GuardedResolver};
use super::{Fetcher, primary_type};

/// Redirect hops followed, as `WebConfig::max_redirects`' default.
const MAX_REDIRECTS: usize = 5;
/// Disk write batch; the only per-download buffer besides one body frame.
const WRITE_BUF: usize = 1 << 20;
/// Leading bytes captured while streaming for magic-byte sniffing.
const HEAD_CAP: usize = 64 * 1024;

/// Whether `name` is an authentication or credential header that must be
/// stripped when a redirect crosses to a different origin.
#[must_use]
pub fn is_auth_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "x-api-key"
            | "api-key"
            | "x-goog-api-key"
            | "xi-api-key"
            | "x-auth-token"
            | "x-access-token"
            | "x-amz-security-token"
    ) || lower.contains("auth")
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("key")
        || lower.contains("cookie")
        || lower.contains("credential")
}

/// Limits of one [`download`].
#[derive(Clone, Debug)]
pub struct DownloadOpts {
    /// Largest body accepted, declared or streamed (`u64::MAX` = uncapped).
    pub max_bytes: u64,
    /// TCP + TLS connect timeout per hop.
    pub connect_timeout: Duration,
    /// No progress (headers or a non-empty body frame) for this long ends the download.
    pub idle_timeout: Duration,
    /// Ends the download even while bytes flow.
    pub deadline: Option<Instant>,
    /// Cancelling ends the download and removes the partial file.
    pub cancel: CancellationToken,
    /// Optional request headers sent to the initial origin; auth/credential
    /// headers ([`is_auth_header`]) are stripped on cross-origin redirects.
    pub headers: Vec<(String, String)>,
    /// Allow private LAN addresses (loopback, RFC 1918, `.local`). Cloud
    /// metadata endpoints stay blocked either way. Default `false` (public only).
    pub allow_private: bool,
    /// Allow plain `http://` in addition to `https://`. Default `false` (HTTPS only).
    pub allow_http: bool,
    /// Test hook: these exact blocked `ip:port` literals pass the guard (loopback). Not reachable from config.
    #[doc(hidden)]
    pub test_allow: Vec<SocketAddr>,
    /// Test hook: trust only this PEM root instead of the platform's. Not reachable from config.
    #[doc(hidden)]
    pub test_root_pem: Option<Vec<u8>>,
}

impl Default for DownloadOpts {
    fn default() -> Self {
        Self {
            max_bytes: 5_000_000_000,
            connect_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(60),
            deadline: None,
            cancel: CancellationToken::new(),
            headers: Vec::new(),
            allow_private: false,
            allow_http: false,
            test_allow: Vec::new(),
            test_root_pem: None,
        }
    }
}

/// A completed download; `dest` holds exactly `bytes` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Downloaded {
    /// Bytes written.
    pub bytes: u64,
    /// BLAKE3 of the bytes, lowercase hex.
    pub blake3: String,
    /// SHA-256 of the bytes, lowercase hex.
    pub sha256: String,
    /// Lowercased primary `Content-Type`, unvalidated: for display only.
    pub media_type: Option<String>,
    /// URL that served the body, after redirects.
    pub final_url: String,
    /// Leading bytes (up to 64 KiB) captured while streaming for magic-byte sniffing.
    pub head: Vec<u8>,
}

/// Why a [`download`] failed. `Display` is short enough for a file card.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    /// Not an absolute URL (or an unusable redirect `Location`).
    #[error("refused: not a valid URL")]
    InvalidUrl,
    /// The URL or a redirect target is not `https`.
    #[error("refused: not HTTPS")]
    NotHttps,
    /// The URL or a redirect target carries `user:pass@`.
    #[error("refused: credentials in the URL")]
    Userinfo,
    /// The SSRF guard refused the host or an address it resolves to.
    #[error("refused: not a public address")]
    NotPublic,
    /// Over `max`: by `Content-Length` (`declared`, nothing read) or by the streamed count.
    #[error("too large: over {}", platform::fmt::bytes(*max))]
    TooLarge {
        /// The limit.
        max: u64,
        /// The declared `Content-Length`; `None` when the stream ran past `max`.
        declared: Option<u64>,
    },
    /// No progress for the idle timeout.
    #[error("stalled: no data for {} s", .0.as_secs())]
    IdleTimeout(Duration),
    /// The caller's deadline passed.
    #[error("expired: deadline reached")]
    Deadline,
    /// The caller's token was cancelled.
    #[error("cancelled")]
    Cancelled,
    /// The final response was not 2xx (or a redirect without `Location`).
    #[error("failed: HTTP {0}")]
    HttpStatus(u16),
    /// More than the redirect limit.
    #[error("refused: too many redirects")]
    Redirects,
    /// Creating or writing `dest`.
    #[error("failed to save: {0}")]
    Io(#[from] std::io::Error),
    /// Connect, TLS or read failure.
    #[error("failed: {0}")]
    Transport(String),
}

/// GET `url` into a new file `dest` (created exclusively, mode 0600), hashing as it streams.
///
/// # Errors
/// See [`DownloadError`]. On any error, or when the future is dropped, a file
/// this call created is removed; an existing `dest` is never touched.
pub async fn download(
    url: &str,
    dest: &Path,
    opts: &DownloadOpts,
) -> Result<Downloaded, DownloadError> {
    let mut current = Url::parse(url.trim()).map_err(|_| DownloadError::InvalidUrl)?;
    let initial_origin = current.origin();
    let mut same_origin = true;
    let client = client(opts)?;
    let mut timer = Timer::new(opts);
    let mut redirects = 0usize;
    let response = loop {
        if let Some(sid) = super::current_session() {
            tools::guard_gate::check_http_redirect_hop(sid, current.as_str())
                .map_err(DownloadError::Transport)?;
        }
        check(&current, opts)?;
        tracing::debug!(url = %current, redirects, same_origin, "download hop");
        let mut req = client.get(current.as_str());
        for (name, value) in &opts.headers {
            if name.eq_ignore_ascii_case("host") || name.eq_ignore_ascii_case("content-length") {
                continue;
            }
            if !same_origin && is_auth_header(name) {
                continue;
            }
            req = req.header(name.as_str(), value.as_str());
        }
        let sent = timer.race(&opts.cancel, req.send());
        let response = sent.await?.map_err(|e| transport(&e))?;
        timer.progress();
        let status = response.status();
        if !Fetcher::is_redirect(status) {
            break response;
        }
        if redirects >= MAX_REDIRECTS {
            return Err(DownloadError::Redirects);
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or(DownloadError::HttpStatus(status.as_u16()))?;
        current = current
            .join(location)
            .map_err(|_| DownloadError::InvalidUrl)?;
        if current.origin() != initial_origin {
            same_origin = false;
        }
        redirects += 1;
    };
    if !response.status().is_success() {
        return Err(DownloadError::HttpStatus(response.status().as_u16()));
    }
    if opts.max_bytes < u64::MAX
        && let Some(len) = response.content_length()
        && len > opts.max_bytes
    {
        return Err(DownloadError::TooLarge {
            max: opts.max_bytes,
            declared: Some(len),
        });
    }
    let media_type = primary_type(response.headers());
    // `file` is declared after `partial`, so it is closed before `partial` removes the path.
    let (mut partial, file) = Partial::create(dest).await?;
    let mut file = tokio::io::BufWriter::with_capacity(WRITE_BUF, file);
    let mut body = response.bytes_stream();
    let mut hasher = blake3::Hasher::new();
    let mut sha = tools::mcp::media::StreamingSha256::new();
    let mut head = Vec::new();
    let mut bytes = 0u64;
    while let Some(frame) = timer.race(&opts.cancel, body.next()).await? {
        let frame = frame.map_err(|e| transport(&e))?;
        if frame.is_empty() {
            continue;
        }
        bytes = bytes.saturating_add(frame.len() as u64);
        if opts.max_bytes < u64::MAX && bytes > opts.max_bytes {
            return Err(DownloadError::TooLarge {
                max: opts.max_bytes,
                declared: None,
            });
        }
        if head.len() < HEAD_CAP {
            let take = (HEAD_CAP - head.len()).min(frame.len());
            head.extend_from_slice(&frame[..take]);
        }
        hasher.update(&frame);
        sha.update(&frame);
        file.write_all(&frame).await?;
        timer.progress();
    }
    file.flush().await?;
    file.get_ref().sync_all().await?;
    partial.keep();
    Ok(Downloaded {
        bytes,
        blake3: hasher.finalize().to_hex().to_string(),
        sha256: sha.finalize_hex(),
        media_type,
        final_url: current.to_string(),
        head,
    })
}

/// The per-download client: guarded resolver, no redirects, no proxy (a proxy
/// would resolve the target itself), connect timeout only — no whole-request
/// timeout. No cookie store, no credentials.
fn client(opts: &DownloadOpts) -> Result<reqwest::Client, DownloadError> {
    let mut builder = reqwest::Client::builder()
        .user_agent(crate::engines::user_agent())
        .connect_timeout(opts.connect_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(GuardedResolver {
            private: opts.allow_private,
            session: super::current_session(),
        })
        .no_proxy()
        .https_only(!opts.allow_http);
    if let Some(pem) = &opts.test_root_pem {
        let root = reqwest::Certificate::from_pem(pem)
            .map_err(|e| DownloadError::Transport(e.to_string()))?;
        builder = builder.tls_certs_only([root]);
    }
    builder
        .build()
        .map_err(|e| DownloadError::Transport(e.to_string()))
}

/// Every hop: scheme check, no userinfo, then the static SSRF guard (denylisted
/// hostnames, blocked IP literals). Hostnames are vetted again at connect time
/// by [`GuardedResolver`].
fn check(url: &Url, opts: &DownloadOpts) -> Result<(), DownloadError> {
    if opts.allow_http {
        if !matches!(url.scheme(), "https" | "http") {
            return Err(DownloadError::NotHttps);
        }
    } else if url.scheme() != "https" {
        return Err(DownloadError::NotHttps);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(DownloadError::Userinfo);
    }
    if url.host().is_none() {
        return Err(DownloadError::InvalidUrl);
    }
    ssrf::check_static(url, &opts.test_allow, opts.allow_private).map_err(|e| {
        tracing::debug!(%url, error = %e, "download refused");
        DownloadError::NotPublic
    })
}

/// A transport error; a resolver refusal of a blocked address is [`DownloadError::NotPublic`].
fn transport(e: &reqwest::Error) -> DownloadError {
    match super::client::ClientError::from_reqwest(e).as_rejected() {
        // `ssrf::resolve_checked`/`vet`: lookup failures start with "DNS ", refusals do not.
        Some(m) if !m.starts_with("DNS ") => DownloadError::NotPublic,
        Some(m) => DownloadError::Transport(m.to_owned()),
        None => DownloadError::Transport(e.to_string()),
    }
}

/// The one timer: fires at `min(deadline, last progress + idle)`.
struct Timer {
    sleep: Pin<Box<Sleep>>,
    idle: Duration,
    deadline: Option<tokio::time::Instant>,
}

impl Timer {
    fn new(opts: &DownloadOpts) -> Self {
        let deadline = opts.deadline.map(tokio::time::Instant::from_std);
        let mut timer = Self {
            sleep: Box::pin(tokio::time::sleep(Duration::ZERO)),
            idle: opts.idle_timeout,
            deadline,
        };
        timer.progress();
        timer
    }

    /// Restart the idle part.
    fn progress(&mut self) {
        let idle = tokio::time::Instant::now() + self.idle;
        let at = self.deadline.map_or(idle, |d| d.min(idle));
        self.sleep.as_mut().reset(at);
    }

    /// `fut`, unless the timer or `cancel` fires first.
    async fn race<F: Future>(
        &mut self,
        cancel: &CancellationToken,
        fut: F,
    ) -> Result<F::Output, DownloadError> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(DownloadError::Cancelled),
            () = self.sleep.as_mut() => Err(match self.deadline {
                Some(d) if tokio::time::Instant::now() >= d => DownloadError::Deadline,
                _ => DownloadError::IdleTimeout(self.idle),
            }),
            out = fut => Ok(out),
        }
    }
}

/// A file this download created; removed on drop unless [`Self::keep`] ran.
struct Partial {
    path: PathBuf,
    keep: bool,
}

impl Partial {
    /// Create `path` exclusively (mode 0600); an existing file is an error and stays untouched.
    async fn create(path: &Path) -> std::io::Result<(Self, tokio::fs::File)> {
        let mut open = tokio::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        open.mode(0o600);
        let file = open.open(path).await?;
        let partial = Self {
            path: path.to_owned(),
            keep: false,
        };
        Ok((partial, file))
    }

    fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
