//! Monolith [`monolith::Fetcher`] adapter backed by `web::fetch::Fetcher` (design doc 252 §4.2, §10.3).
//!
//! Enforces:
//! - SSRF `check_url` on every asset request and every redirect hop (up to 10 hops)
//! - Per-asset byte cap (8 MB default; 1 MB for fonts) and cumulative byte cap (24 MB default; 4 MB for fonts)
//! - Bounded decompression ratio guard against zip/gzip bombs
//! - Scoped cookies: cookies from the shared profile are sent **only** to the page's own
//!   registrable domain (`webprofile::site_of`), never to third-party hosts
//! - Records every skipped asset for the manifest.

use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flate2::read::{DeflateDecoder, GzDecoder};
use monolith::{FetchRequest, FetchResponse, Fetcher as MonolithFetcher, MonolithError};
use tokio::runtime::Handle;
use url::Url;
use web::fetch::Fetcher as WebFetcher;

use crate::budgets::{
    MAX_ASSET_BYTES, MAX_FONT_BYTES, MAX_INFLATE_RATIO, MAX_TOTAL_ASSET_BYTES, MAX_TOTAL_FONT_BYTES,
};
use crate::manifest::SkippedAsset;

/// Cookie policy for subresource fetches during one archive capture (252 §9.3).
#[derive(Clone, Debug, Default)]
pub struct AssetCookiePolicy {
    /// Registrable domain (`eTLD+1`) allowed to receive the cookie header.
    pub page_site: Option<String>,
    /// Pre-formatted `Cookie` header value (only sent when `webprofile::site_of(host) == page_site`).
    pub cookie_header: Option<String>,
}

impl AssetCookiePolicy {
    /// Anonymous policy: never sends cookies.
    #[must_use]
    pub fn anonymous() -> Self {
        Self::default()
    }

    /// Scoped policy: sends `cookie_header` only to hosts whose `webprofile::site_of` matches `page_site`.
    #[must_use]
    pub fn for_site(page_site: String, cookie_header: String) -> Self {
        Self {
            page_site: Some(page_site),
            cookie_header: Some(cookie_header),
        }
    }

    /// Returns the `Cookie` header to send for `url`, or `None` if third-party or anonymous.
    #[must_use]
    pub fn cookie_for(&self, url: &Url) -> Option<&str> {
        let allowed_site = self.page_site.as_deref()?;
        let cookie = self.cookie_header.as_deref().filter(|s| !s.is_empty())?;
        let host = url.host_str()?;
        if webprofile::site_of(host) == allowed_site {
            Some(cookie)
        } else {
            None
        }
    }
}

/// Pluggable [`monolith::Fetcher`] wrapping `web::fetch::Fetcher`.
pub struct TheuthFetcher {
    fetcher: Arc<WebFetcher>,
    handle: Handle,
    allow_lan: bool,
    cookies: AssetCookiePolicy,
    max_asset_bytes: u64,
    max_total_bytes: u64,
    max_font_bytes: u64,
    max_total_font_bytes: u64,
    per_asset_timeout: Duration,
    total_bytes: AtomicU64,
    total_font_bytes: AtomicU64,
    skipped: Mutex<Vec<SkippedAsset>>,
}

impl TheuthFetcher {
    /// Construct a new monolith fetcher adapter over `fetcher`.
    #[must_use]
    pub fn new(fetcher: Arc<WebFetcher>, handle: Handle, cookies: AssetCookiePolicy) -> Self {
        Self {
            fetcher,
            handle,
            allow_lan: tools::egress::lan(),
            cookies,
            max_asset_bytes: MAX_ASSET_BYTES,
            max_total_bytes: MAX_TOTAL_ASSET_BYTES,
            max_font_bytes: MAX_FONT_BYTES,
            max_total_font_bytes: MAX_TOTAL_FONT_BYTES,
            per_asset_timeout: Duration::from_secs(15),
            total_bytes: AtomicU64::new(0),
            total_font_bytes: AtomicU64::new(0),
            skipped: Mutex::new(Vec::new()),
        }
    }

    /// Override per-asset and cumulative byte limits (useful in tests and budget-capped captures).
    #[must_use]
    pub fn with_caps(mut self, max_asset_bytes: u64, max_total_bytes: u64) -> Self {
        self.max_asset_bytes = max_asset_bytes;
        self.max_total_bytes = max_total_bytes;
        self
    }

    /// Snapshot every asset skipped so far.
    #[must_use]
    pub fn skipped_assets(&self) -> Vec<SkippedAsset> {
        self.skipped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn record_skipped(&self, url: &str, kind: &str, bytes: Option<u64>, why: &str) {
        let mut list = self.skipped.lock().unwrap_or_else(|e| e.into_inner());
        if !list.iter().any(|s| s.url == url) {
            list.push(SkippedAsset {
                url: url.to_owned(),
                kind: kind.to_owned(),
                bytes,
                why: why.to_owned(),
            });
        }
    }
}

fn looks_like_font(url: &Url, content_type: Option<&str>) -> bool {
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower.starts_with("font/")
            || lower.contains("font-woff")
            || lower.contains("font-sfnt")
            || lower.contains("fontobject")
        {
            return true;
        }
    }
    let path = url.path().to_ascii_lowercase();
    [".woff2", ".woff", ".ttf", ".otf", ".eot"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

fn looks_like_media(url: &Url, content_type: Option<&str>) -> bool {
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower.starts_with("video/") || lower.starts_with("audio/") {
            return true;
        }
    }
    let path = url.path().to_ascii_lowercase();
    [
        ".mp4", ".webm", ".mov", ".m4v", ".mp3", ".wav", ".ogg", ".m4a", ".flac",
    ]
    .iter()
    .any(|ext| path.ends_with(ext))
}

fn guess_kind(url: &Url, content_type: Option<&str>) -> &'static str {
    if looks_like_font(url, content_type) {
        return "font";
    }
    if looks_like_media(url, content_type) {
        return "media";
    }
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower.starts_with("image/") {
            return "image";
        }
        if lower.starts_with("text/css") {
            return "style";
        }
    }
    let path = url.path().to_ascii_lowercase();
    if [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".ico", ".avif",
    ]
    .iter()
    .any(|e| path.ends_with(e))
    {
        return "image";
    }
    if path.ends_with(".css") {
        return "style";
    }
    "other"
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Decompress `body` with a strict byte cap and inflation-ratio guard (252 §10.3).
pub fn decode_bounded(
    body: Vec<u8>,
    content_encoding: Option<&str>,
    max_output_bytes: usize,
) -> Result<Vec<u8>, String> {
    let Some(enc) = content_encoding
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("identity"))
    else {
        if body.len() > max_output_bytes {
            return Err(format!("body exceeds {max_output_bytes} byte cap"));
        }
        return Ok(body);
    };
    let enc_lower = enc.to_ascii_lowercase();
    // Cap inflated output at min(max_output_bytes, max(64 KiB, compressed * MAX_INFLATE_RATIO)).
    let ratio_cap = body.len().saturating_mul(MAX_INFLATE_RATIO).max(64 * 1024);
    let effective_cap = max_output_bytes.min(ratio_cap);

    let mut out = Vec::new();
    let limit = (effective_cap as u64).saturating_add(1);
    match enc_lower.as_str() {
        "gzip" | "x-gzip" => {
            let mut dec = GzDecoder::new(body.as_slice()).take(limit);
            dec.read_to_end(&mut out)
                .map_err(|e| format!("gzip decode failed: {e}"))?;
        }
        "deflate" => {
            let mut dec = DeflateDecoder::new(body.as_slice()).take(limit);
            dec.read_to_end(&mut out)
                .map_err(|e| format!("deflate decode failed: {e}"))?;
        }
        _ => {
            // Unknown or already-decoded encoding: keep bounded raw bytes.
            if body.len() > max_output_bytes {
                return Err(format!("body exceeds {max_output_bytes} byte cap"));
            }
            return Ok(body);
        }
    }
    if out.len() > effective_cap {
        return Err(format!(
            "decompressed body exceeded safe limit ({effective_cap} bytes, ratio guard)"
        ));
    }
    Ok(out)
}

impl MonolithFetcher for TheuthFetcher {
    fn fetch(&self, request: &FetchRequest) -> Result<FetchResponse, MonolithError> {
        if request.is_cancelled() {
            return Err(MonolithError::Cancelled);
        }
        let url_str = request.url.as_str();
        let pre_is_font = looks_like_font(&request.url, None);
        let pre_is_media = looks_like_media(&request.url, None);

        // Video and audio sources are dropped by design (252 §5.1, §5.3).
        if pre_is_media {
            self.record_skipped(url_str, "media", None, "policy_media_dropped");
            return Err(MonolithError::Blocked(
                "audio/video media sources are not inlined".to_owned(),
            ));
        }

        let used_total = self.total_bytes.load(Ordering::Relaxed);
        if used_total >= self.max_total_bytes {
            self.record_skipped(
                url_str,
                guess_kind(&request.url, None),
                None,
                "max_total_size",
            );
            return Err(MonolithError::SizeLimitExceeded {
                url: url_str.to_owned(),
                limit: self.max_total_bytes,
            });
        }
        let remaining_total = self.max_total_bytes.saturating_sub(used_total);

        let mut cap = self.max_asset_bytes.min(remaining_total);
        if let Some(req_cap) = request.max_bytes {
            cap = cap.min(req_cap);
        }
        if pre_is_font {
            let used_fonts = self.total_font_bytes.load(Ordering::Relaxed);
            if used_fonts >= self.max_total_font_bytes {
                self.record_skipped(url_str, "font", None, "font_cap");
                return Err(MonolithError::SizeLimitExceeded {
                    url: url_str.to_owned(),
                    limit: self.max_total_font_bytes,
                });
            }
            cap = cap
                .min(self.max_font_bytes)
                .min(self.max_total_font_bytes.saturating_sub(used_fonts));
        }

        let mut headers: Vec<(String, String)> = request
            .headers
            .iter()
            .filter(|(k, _)| {
                !k.eq_ignore_ascii_case("cookie") && !k.eq_ignore_ascii_case("authorization")
            })
            .cloned()
            .collect();
        if let Some(cookie) = self.cookies.cookie_for(&request.url) {
            headers.push(("cookie".to_owned(), cookie.to_owned()));
        }

        let timeout = request
            .timeout
            .map(|t| t.min(self.per_asset_timeout))
            .unwrap_or(self.per_asset_timeout);
        let cap_usize = usize::try_from(cap).unwrap_or(usize::MAX);

        let raw = self
            .handle
            .block_on(tools::egress::scope(
                self.allow_lan,
                self.fetcher
                    .request_asset("GET", url_str, &headers, cap_usize, Some(timeout)),
            ))
            .map_err(|e| match e {
                web::fetch::FetchError::Rejected(msg) => {
                    self.record_skipped(url_str, guess_kind(&request.url, None), None, "blocked");
                    MonolithError::Blocked(msg)
                }
                web::fetch::FetchError::Failed(msg) => {
                    let why = if msg.to_ascii_lowercase().contains("timed out") {
                        "timeout"
                    } else {
                        "network"
                    };
                    self.record_skipped(url_str, guess_kind(&request.url, None), None, why);
                    MonolithError::Network(msg)
                }
            })?;

        let content_type = header_value(&raw.headers, "content-type");
        let kind = guess_kind(&request.url, content_type);

        if looks_like_media(&request.url, content_type) {
            self.record_skipped(
                url_str,
                "media",
                Some(raw.body.len() as u64),
                "policy_media_dropped",
            );
            return Err(MonolithError::Blocked(
                "audio/video media sources are not inlined".to_owned(),
            ));
        }

        if raw.too_large {
            let cl =
                header_value(&raw.headers, "content-length").and_then(|v| v.parse::<u64>().ok());
            self.record_skipped(url_str, kind, cl, "max_asset_size");
            return Err(MonolithError::SizeLimitExceeded {
                url: url_str.to_owned(),
                limit: cap,
            });
        }

        let encoding = header_value(&raw.headers, "content-encoding");
        let decoded = match decode_bounded(raw.body, encoding, cap_usize) {
            Ok(b) => b,
            Err(why) => {
                self.record_skipped(url_str, kind, None, "inflate_limit");
                return Err(MonolithError::SizeLimitExceeded {
                    url: format!("{url_str} ({why})"),
                    limit: cap,
                });
            }
        };

        let size = decoded.len() as u64;
        if kind == "font" {
            if size > self.max_font_bytes {
                self.record_skipped(url_str, "font", Some(size), "font_cap");
                return Err(MonolithError::SizeLimitExceeded {
                    url: url_str.to_owned(),
                    limit: self.max_font_bytes,
                });
            }
            let prev_fonts = self.total_font_bytes.fetch_add(size, Ordering::Relaxed);
            if prev_fonts.saturating_add(size) > self.max_total_font_bytes {
                self.record_skipped(url_str, "font", Some(size), "font_cap");
                return Err(MonolithError::SizeLimitExceeded {
                    url: url_str.to_owned(),
                    limit: self.max_total_font_bytes,
                });
            }
        }

        let prev_total = self.total_bytes.fetch_add(size, Ordering::Relaxed);
        if prev_total.saturating_add(size) > self.max_total_bytes {
            self.record_skipped(url_str, kind, Some(size), "max_total_size");
            return Err(MonolithError::SizeLimitExceeded {
                url: url_str.to_owned(),
                limit: self.max_total_bytes,
            });
        }

        let final_url = Url::parse(&raw.url).unwrap_or_else(|_| request.url.clone());
        // Strip Content-Encoding since we already decoded (or verified identity) and never pass Set-Cookie.
        let clean_headers: Vec<(String, String)> = raw
            .headers
            .into_iter()
            .filter(|(k, _)| {
                !k.eq_ignore_ascii_case("content-encoding") && !k.eq_ignore_ascii_case("set-cookie")
            })
            .collect();

        Ok(FetchResponse {
            url: final_url,
            status: raw.status,
            headers: clean_headers,
            body: decoded,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    #[test]
    fn cookie_policy_scopes_to_registrable_domain_only() {
        let pol = AssetCookiePolicy::for_site("lwn.net".into(), "sid=abc".into());
        assert_eq!(
            pol.cookie_for(&Url::parse("https://lwn.net/img/a.png").unwrap()),
            Some("sid=abc")
        );
        assert_eq!(
            pol.cookie_for(&Url::parse("https://static.lwn.net/img/a.png").unwrap()),
            Some("sid=abc")
        );
        assert_eq!(
            pol.cookie_for(&Url::parse("https://cdn.thirdparty.example/a.png").unwrap()),
            None
        );
    }

    #[test]
    fn decode_bounded_rejects_gzip_bomb() {
        let zeros = vec![0u8; 512 * 1024]; // 512 KB of zeros compresses to ~550 bytes (~930x ratio)
        let mut enc = GzEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&zeros).unwrap();
        let compressed = enc.finish().unwrap();
        assert!(compressed.len() < 2000);

        let err = decode_bounded(compressed, Some("gzip"), 8 * 1024 * 1024).unwrap_err();
        assert!(
            err.contains("ratio guard") || err.contains("exceeded"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn decode_bounded_accepts_normal_gzip() {
        let text =
            b"Hello world! Normal HTML/CSS asset payload with reasonable entropy 1234567890.";
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(text).unwrap();
        let compressed = enc.finish().unwrap();

        let decoded = decode_bounded(compressed, Some("gzip"), 1024 * 1024).unwrap();
        assert_eq!(decoded, text);
    }
}
