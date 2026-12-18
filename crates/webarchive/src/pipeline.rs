//! End-to-end capture pipeline producing a [`Manifest`] and format blobs (design doc 252 §9).

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use monolith::{
    CapturedPage, MonolithOptions, MonolithOutputFormat, Session as MonolithSession,
    create_monolithic_document_from_capture, create_monolithic_document_from_data,
};
use sha2::{Digest, Sha256};
use tokio::runtime::Handle;
use url::Url;
use web::fetch::Fetcher as WebFetcher;
use web::fetch::issue::IssueKind;

use crate::budgets::{MAX_ASSET_BYTES, MAX_PAGE_HTML_BYTES, MAX_TOTAL_ASSET_BYTES};
use crate::fetcher::{AssetCookiePolicy, TheuthFetcher, decode_bounded};
use crate::manifest::{
    CaptureSource, CaptureVia, FormatEntry, FormatStatus, Formats, HttpMeta, Manifest,
    SkippedAsset, canonical_url_key, enforce_manifest_budget, normalize_text_sha256,
};
use crate::reader::{
    encode_thumbnail, extract_pdf_markdown, extract_reader, make_excerpt, markdown_to_html,
    promote_lazy_images, reading_minutes, stitch_tile_screenshots, word_count,
};
use crate::sanitize::{extract_outbound_links, sanitize_page_html, sanitize_reader_html};

/// Requested format set for a capture.
#[derive(Clone, Debug)]
pub struct RequestedFormats {
    /// Capture reader markdown + reader HTML.
    pub reader: bool,
    /// Capture single-file page HTML via monolith.
    pub page: bool,
    /// Capture screenshot (tile stitched in P1; pending otherwise when requested).
    pub shot: bool,
    /// Capture thumbnail.
    pub thumb: bool,
}

impl Default for RequestedFormats {
    fn default() -> Self {
        Self {
            reader: true,
            page: true,
            shot: true,
            thumb: true,
        }
    }
}

impl RequestedFormats {
    /// Parse `formats` argument from `archive_page` (252 §7.1).
    /// `None` → default (`["reader", "page", "shot"]` + thumb);
    /// `["minimal"]` → reader + thumb only.
    #[must_use]
    pub fn from_names(names: Option<&[String]>) -> Self {
        let Some(names) = names else {
            return Self::default();
        };
        if names.is_empty() {
            return Self::default();
        }
        if names.iter().any(|n| n.eq_ignore_ascii_case("minimal")) {
            return Self {
                reader: true,
                page: false,
                shot: false,
                thumb: true,
            };
        }
        let has = |k: &str| names.iter().any(|n| n.eq_ignore_ascii_case(k));
        Self {
            reader: has("reader"),
            page: has("page"),
            shot: has("shot") || has("screenshot"),
            thumb: true,
        }
    }
}

/// Live tile capture payload obtained from `WebViewOp::Script(SNAPSHOT_SCRIPT)` and `Snapshot`.
#[derive(Clone, Debug)]
pub struct TileSnapshotInput {
    /// JSON string returned by evaluating [`crate::SNAPSHOT_SCRIPT`] in the tile.
    pub snapshot_json: String,
    /// Zero or more viewport PNG/JPEG screenshots to stitch vertically into `shot.jpg`.
    pub screenshots: Vec<Vec<u8>>,
}

/// Input source for [`capture_page`].
#[derive(Clone, Debug)]
pub enum CaptureInput {
    /// Fetch a URL over HTTP (optionally supplying pre-rendered HTML from `scrape::Scrape::fetch_dom`).
    Url {
        /// Requested URL.
        url: String,
        /// Optional pre-fetched/rendered `(final_url, html, via, http_status, content_type)`.
        prefetched: Option<PrefetchedHtml>,
    },
    /// Capture directly from the user's open web view tile.
    Tile(TileSnapshotInput),
}

/// Pre-fetched HTML produced by the `scrape` ladder before calling [`capture_page`].
#[derive(Clone, Debug)]
pub struct PrefetchedHtml {
    /// Final URL after redirects.
    pub final_url: String,
    /// HTML document text.
    pub html: String,
    /// How it was fetched (`Fetch` or `Obscura`).
    pub via: CaptureVia,
    /// HTTP status code.
    pub status: u16,
    /// Content-Type header value.
    pub content_type: String,
}

/// Options controlling one capture run.
#[derive(Clone, Debug)]
pub struct CaptureOptions {
    /// Formats to produce.
    pub formats: RequestedFormats,
    /// Source tag (`url`, `tile`, `batch`, `share`, `import`).
    pub source: CaptureSource,
    /// Capturing engine id.
    pub engine: String,
    /// Capturing session id, if any.
    pub session: Option<String>,
    /// Optional user note.
    pub note: Option<String>,
    /// Previous snapshot manifest id for this `url_key`, if any.
    pub prev_snapshot: Option<String>,
    /// Whether this capture uses user sign-in cookies or a signed-in tile.
    pub credentialed: bool,
    /// Cookie policy for monolith / reader asset fetches (scoped to page eTLD+1).
    pub cookie_policy: AssetCookiePolicy,
    /// True when the engine is over `archive.max_bytes`: save metadata, reader and thumb only,
    /// marking heavier formats `skipped:budget` (252 §5.4).
    pub over_budget: bool,
    /// Override per-asset cap (defaults to 8 MB).
    pub max_asset_bytes: u64,
    /// Override total asset cap (defaults to 24 MB).
    pub max_total_asset_bytes: u64,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            formats: RequestedFormats::default(),
            source: CaptureSource::Url,
            engine: "local".to_owned(),
            session: None,
            note: None,
            prev_snapshot: None,
            credentialed: false,
            cookie_policy: AssetCookiePolicy::anonymous(),
            over_budget: false,
            max_asset_bytes: MAX_ASSET_BYTES,
            max_total_asset_bytes: MAX_TOTAL_ASSET_BYTES,
        }
    }
}

/// Raw format blobs ready to be written content-addressed into `<data_dir>/artifacts/`.
#[derive(Clone, Debug, Default)]
pub struct CaptureBlobs {
    /// `(blob_filename, bytes, full_sha256_hex)` for `reader.md`.
    pub reader_md: Option<(String, Vec<u8>, String)>,
    /// `(blob_filename, bytes, full_sha256_hex)` for `reader.html`.
    pub reader_html: Option<(String, Vec<u8>, String)>,
    /// `(blob_filename, bytes, full_sha256_hex)` for `page.html`.
    pub page_html: Option<(String, Vec<u8>, String)>,
    /// `(blob_filename, bytes, full_sha256_hex)` for `shot.jpg`.
    pub shot: Option<(String, Vec<u8>, String)>,
    /// `(blob_filename, bytes, full_sha256_hex)` for `thumb.jpg`.
    pub thumb: Option<(String, Vec<u8>, String)>,
    /// `(blob_filename, bytes, full_sha256_hex)` for direct `pdf`.
    pub pdf: Option<(String, Vec<u8>, String)>,
    /// `(blob_filename, bytes, full_sha256_hex)` for direct `image`.
    pub image: Option<(String, Vec<u8>, String)>,
}

impl CaptureBlobs {
    /// All blobs as `(filename, bytes)` pairs.
    #[must_use]
    pub fn all_files(&self) -> Vec<(&str, &[u8])> {
        let mut out = Vec::new();
        for (name, bytes, _) in [
            &self.reader_md,
            &self.reader_html,
            &self.page_html,
            &self.shot,
            &self.thumb,
            &self.pdf,
            &self.image,
        ]
        .into_iter()
        .flatten()
        {
            out.push((name.as_str(), bytes.as_slice()));
        }
        out
    }
}

/// Complete output of [`capture_page`].
#[derive(Clone, Debug)]
pub struct CaptureOutput {
    /// Finalised manifest (guaranteed ≤ 64 KB serialized).
    pub manifest: Manifest,
    /// Serialised manifest JSON bytes.
    pub manifest_bytes: Vec<u8>,
    /// All captured format blobs to persist alongside the manifest.
    pub blobs: CaptureBlobs,
}

fn hash_blob(ext: &str, bytes: &[u8]) -> (String, String) {
    let full = hex::encode(Sha256::digest(bytes));
    let stem = &full[..16];
    (format!("{stem}.{ext}"), full)
}

fn site_of_url(raw: &str) -> String {
    Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .map(|h| h.strip_prefix("www.").unwrap_or(&h).to_owned())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn extract_canonical_link(html: &str, base_url: &str) -> Option<String> {
    use std::cell::RefCell;
    use std::rc::Rc;
    let found = Rc::new(RefCell::new(Option::<String>::None));
    let slot = found.clone();
    let _ = lol_html::rewrite_str(
        html,
        lol_html::RewriteStrSettings {
            element_content_handlers: vec![lol_html::element!("link[rel][href]", move |el| {
                if slot.borrow().is_some() {
                    return Ok(());
                }
                let rel = el.get_attribute("rel").unwrap_or_default();
                if rel
                    .split_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("canonical"))
                    && let Some(href) = el.get_attribute("href")
                {
                    let trimmed = href.trim();
                    if !trimmed.is_empty() {
                        *slot.borrow_mut() = Some(trimmed.to_owned());
                    }
                }
                Ok(())
            })],
            ..lol_html::RewriteStrSettings::new()
        },
    );
    let raw = found.borrow().clone()?;
    let resolved = Url::parse(&raw)
        .ok()
        .or_else(|| Url::parse(base_url).ok().and_then(|b| b.join(&raw).ok()))?;
    matches!(resolved.scheme(), "http" | "https").then(|| resolved.to_string())
}

fn header_ci<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn detect_paywall(html: &str) -> Option<String> {
    use std::sync::LazyLock;
    static JSON_LD_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?is)<script[^>]*type\s*=\s*["']application/ld\+json["'][^>]*>(.*?)</script>"#,
        )
        .expect("valid json-ld regex")
    });
    static PAYWALL_ATTR_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(?:class|id)\s*=\s*["'][^"']*(?:paywall|meter-wall|subscriber-only|regwall)[^"']*["']"#)
            .expect("valid paywall regex")
    });
    fn json_ld_paywalled(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::Object(map) => {
                if let Some(acc) = map.get("isAccessibleForFree")
                    && (acc == &serde_json::Value::Bool(false)
                        || acc
                            .as_str()
                            .is_some_and(|s| s.eq_ignore_ascii_case("false")))
                {
                    return true;
                }
                map.values().any(json_ld_paywalled)
            }
            serde_json::Value::Array(arr) => arr.iter().any(json_ld_paywalled),
            _ => false,
        }
    }
    if html.is_empty() {
        return None;
    }
    for cap in JSON_LD_RE.captures_iter(html) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(cap[1].trim())
            && json_ld_paywalled(&val)
        {
            return Some("paywall: isAccessibleForFree=false".to_owned());
        }
    }
    if PAYWALL_ATTR_RE.is_match(html) {
        return Some("paywall: paywall container detected".to_owned());
    }
    None
}

fn is_pdf_content(content_type: &str, url: &str, bytes: &[u8]) -> bool {
    let ct = content_type.to_ascii_lowercase();
    ct.contains("application/pdf")
        || bytes.starts_with(b"%PDF-")
        || url.to_ascii_lowercase().ends_with(".pdf")
}

fn is_image_content(content_type: &str) -> bool {
    let ct = content_type.to_ascii_lowercase();
    ct.starts_with("image/") && !ct.contains("svg")
}

fn image_ext_for(content_type: &str, bytes: &[u8]) -> &'static str {
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("png") || bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if ct.contains("webp") {
        "webp"
    } else if ct.contains("gif") {
        "gif"
    } else {
        "jpg"
    }
}

/// Run the Phase 1 web archive capture pipeline (design doc 252 §9).
pub async fn capture_page(
    input: CaptureInput,
    fetcher: Arc<WebFetcher>,
    opts: CaptureOptions,
) -> anyhow::Result<CaptureOutput> {
    let captured_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    match input {
        CaptureInput::Tile(tile) => capture_tile(tile, fetcher, opts, captured_at).await,
        CaptureInput::Url { url, prefetched } => {
            capture_url(url, prefetched, fetcher, opts, captured_at).await
        }
    }
}

async fn capture_tile(
    tile: TileSnapshotInput,
    fetcher: Arc<WebFetcher>,
    opts: CaptureOptions,
    captured_at: String,
) -> anyhow::Result<CaptureOutput> {
    let captured = CapturedPage::from_snapshot_json(&tile.snapshot_json)
        .map_err(|e| anyhow::anyhow!("tile snapshot invalid: {e}"))?;
    let page_url = captured.url.clone();
    let html_with_lazy = promote_lazy_images(&captured.html);
    let canonical =
        extract_canonical_link(&html_with_lazy, &page_url).unwrap_or_else(|| page_url.clone());
    let url_key = canonical_url_key(&canonical);
    let site = site_of_url(&page_url);

    let mut blobs = CaptureBlobs::default();
    let mut formats = Formats::default();
    let mut skipped: Vec<SkippedAsset> = Vec::new();

    // 1. Reader extraction.
    let reader = if opts.formats.reader {
        Some(
            extract_reader(
                &html_with_lazy,
                &page_url,
                opts.credentialed,
                Some(fetcher.clone()),
                &opts.cookie_policy,
            )
            .await,
        )
    } else {
        None
    };

    let mut title = captured.title.trim().to_owned();
    let mut byline = None;
    let mut lang = None;
    let mut published = None;
    let mut modified = None;
    let mut excerpt = None;
    let mut words = 0u32;
    let mut reading_min = 0u32;
    let mut text_sha256 = None;
    let mut lead_img_bytes = None;

    if let Some(r) = reader {
        if title.is_empty()
            && let Some(rt) = r.title
        {
            title = rt;
        }
        byline = r.byline;
        lang = r.lang;
        published = r.published;
        modified = r.modified;
        excerpt = r.excerpt;
        words = r.words;
        reading_min = r.reading_min;
        lead_img_bytes = r.lead_image_bytes;

        if !r.markdown.trim().is_empty() {
            text_sha256 = Some(normalize_text_sha256(&r.markdown));
            let md_bytes = r.markdown.into_bytes();
            let (blob, sha) = hash_blob("md", &md_bytes);
            formats.reader_md = FormatEntry {
                status: FormatStatus::ok(),
                blob: Some(blob.clone()),
                bytes: Some(md_bytes.len() as u64),
                sha256: Some(sha.clone()),
                ..FormatEntry::default()
            };
            blobs.reader_md = Some((blob, md_bytes, sha));
        } else {
            formats.reader_md = FormatEntry::failed("extract", Some("empty reader text".into()));
        }

        if !r.html.trim().is_empty() {
            let html_bytes = r.html.into_bytes();
            let (blob, sha) = hash_blob("html", &html_bytes);
            formats.reader_html = FormatEntry {
                status: if r.skipped_images > 0 {
                    FormatStatus::partial()
                } else {
                    FormatStatus::ok()
                },
                blob: Some(blob.clone()),
                bytes: Some(html_bytes.len() as u64),
                sha256: Some(sha.clone()),
                skipped_assets: (r.skipped_images > 0).then_some(r.skipped_images),
                ..FormatEntry::default()
            };
            blobs.reader_html = Some((blob, html_bytes, sha));
        } else {
            formats.reader_html = FormatEntry::failed("extract", Some("empty reader html".into()));
        }
    }

    // 2. Single-file page via monolith.
    if opts.formats.page {
        if opts.over_budget {
            formats.page_html =
                FormatEntry::skipped("budget", Some("engine archive.max_bytes exceeded".into()));
        } else {
            let mut captured_for_monolith = captured;
            captured_for_monolith.html = html_with_lazy.clone();
            match run_monolith_capture(captured_for_monolith, fetcher.clone(), &opts).await {
                Ok((clean_html, mut mono_skipped)) => {
                    let skipped_count = u32::try_from(mono_skipped.len()).unwrap_or(u32::MAX);
                    skipped.append(&mut mono_skipped);
                    let page_bytes = clean_html.into_bytes();
                    if page_bytes.len() > MAX_PAGE_HTML_BYTES {
                        formats.page_html = FormatEntry::skipped(
                            "size",
                            Some(format!(
                                "page exceeds {} MB cap",
                                MAX_PAGE_HTML_BYTES / (1024 * 1024)
                            )),
                        );
                    } else {
                        let (blob, sha) = hash_blob("html", &page_bytes);
                        formats.page_html = FormatEntry {
                            status: if skipped_count > 0 {
                                FormatStatus::partial()
                            } else {
                                FormatStatus::ok()
                            },
                            blob: Some(blob.clone()),
                            bytes: Some(page_bytes.len() as u64),
                            sha256: Some(sha.clone()),
                            skipped_assets: (skipped_count > 0).then_some(skipped_count),
                            ..FormatEntry::default()
                        };
                        blobs.page_html = Some((blob, page_bytes, sha));
                    }
                }
                Err(e) => {
                    formats.page_html = FormatEntry::failed("render", Some(e.to_string()));
                }
            }
        }
    }

    // 3. Screenshot from tile snapshots.
    let mut shot_for_thumb: Option<Vec<u8>> = None;
    if opts.formats.shot {
        if opts.over_budget {
            formats.shot =
                FormatEntry::skipped("budget", Some("engine archive.max_bytes exceeded".into()));
        } else if !tile.screenshots.is_empty() {
            if let Some((jpg, w, h, truncated)) = stitch_tile_screenshots(&tile.screenshots) {
                shot_for_thumb = Some(jpg.clone());
                let (blob, sha) = hash_blob("jpg", &jpg);
                formats.shot = FormatEntry {
                    status: FormatStatus::ok(),
                    blob: Some(blob.clone()),
                    bytes: Some(jpg.len() as u64),
                    sha256: Some(sha.clone()),
                    w: Some(w),
                    h: Some(h),
                    truncated: Some(truncated),
                    renderer: Some("tile".into()),
                    ..FormatEntry::default()
                };
                blobs.shot = Some((blob, jpg, sha));
            } else {
                formats.shot =
                    FormatEntry::failed("render", Some("screenshot decode failed".into()));
            }
        } else {
            formats.shot = FormatEntry::pending();
        }
    }

    // 4. Thumbnail from screenshot or lead image.
    if opts.formats.thumb {
        let thumb_src = shot_for_thumb.as_deref().or(lead_img_bytes.as_deref());
        if let Some(src_bytes) = thumb_src
            && let Some(thumb_jpg) = encode_thumbnail(src_bytes)
        {
            let (blob, sha) = hash_blob("jpg", &thumb_jpg);
            formats.thumb = FormatEntry {
                status: FormatStatus::ok(),
                blob: Some(blob.clone()),
                bytes: Some(thumb_jpg.len() as u64),
                sha256: Some(sha.clone()),
                w: Some(crate::budgets::THUMB_WIDTH),
                h: Some(crate::budgets::THUMB_HEIGHT),
                ..FormatEntry::default()
            };
            blobs.thumb = Some((blob, thumb_jpg, sha));
        }
    }

    if title.is_empty() {
        title = site.clone();
    }
    let links = extract_outbound_links(&html_with_lazy, &page_url, opts.credentialed, 60);

    let mut manifest = Manifest {
        v: 1,
        url: page_url.clone(),
        final_url: page_url,
        canonical,
        url_key,
        title,
        site,
        byline,
        lang,
        published,
        modified,
        excerpt,
        words,
        reading_min,
        http: HttpMeta {
            status: 200,
            content_type: "text/html; charset=utf-8".into(),
        },
        captured_at,
        engine: opts.engine,
        session: opts.session,
        source: opts.source,
        via: CaptureVia::TileDom,
        credentialed: opts.credentialed,
        formats,
        skipped,
        skipped_truncated: None,
        links,
        text_sha256,
        prev: opts.prev_snapshot,
        note: opts.note,
        why: None,
    };
    let manifest_bytes = enforce_manifest_budget(&mut manifest)?;
    Ok(CaptureOutput {
        manifest,
        manifest_bytes,
        blobs,
    })
}

async fn capture_url(
    raw_url: String,
    prefetched: Option<PrefetchedHtml>,
    fetcher: Arc<WebFetcher>,
    opts: CaptureOptions,
    captured_at: String,
) -> anyhow::Result<CaptureOutput> {
    let parsed_url = Url::parse(&raw_url).map_err(|e| anyhow::anyhow!("invalid URL: {e}"))?;
    anyhow::ensure!(
        matches!(parsed_url.scheme(), "http" | "https"),
        "only http(s) URLs can be archived"
    );

    let mut blobs = CaptureBlobs::default();
    let mut formats = Formats::default();
    let mut skipped: Vec<SkippedAsset> = Vec::new();

    // Acquire primary document: either prefetched HTML or HTTP GET (with PDF/image sniff).
    let (final_url, status, content_type, via, html_opt) = if let Some(pre) = prefetched {
        (
            pre.final_url,
            pre.status,
            pre.content_type,
            pre.via,
            Some(pre.html),
        )
    } else {
        let mut req_headers = vec![(
            "accept".to_owned(),
            "text/html,application/xhtml+xml,application/pdf,image/*;q=0.9,*/*;q=0.8".to_owned(),
        )];
        if let Some(cookie) = opts.cookie_policy.cookie_for(&parsed_url) {
            req_headers.push(("cookie".to_owned(), cookie.to_owned()));
        }
        let max_doc = 20 * 1024 * 1024usize;
        let resp = match fetcher
            .request_asset(
                "GET",
                &raw_url,
                &req_headers,
                max_doc,
                Some(Duration::from_secs(15)),
            )
            .await
        {
            Ok(r) => r,
            Err(web::fetch::FetchError::Rejected(msg)) => {
                return build_failed_output(&raw_url, opts, captured_at, "blocked", msg, 0);
            }
            Err(web::fetch::FetchError::Failed(msg)) => {
                let code = if msg.to_ascii_lowercase().contains("timed out") {
                    "timeout"
                } else {
                    "network"
                };
                return build_failed_output(&raw_url, opts, captured_at, code, msg, 0);
            }
        };

        if resp.too_large {
            return build_failed_output(
                &raw_url,
                opts,
                captured_at,
                "size",
                "document exceeded 20 MB cap".into(),
                resp.status,
            );
        }
        let ct = header_ci(&resp.headers, "content-type")
            .unwrap_or("text/html; charset=utf-8")
            .to_owned();
        let enc = header_ci(&resp.headers, "content-encoding");
        let body = match decode_bounded(resp.body, enc, max_doc) {
            Ok(b) => b,
            Err(why) => {
                return build_failed_output(&raw_url, opts, captured_at, "size", why, resp.status);
            }
        };

        // Direct PDF capture (252 §5.1).
        if is_pdf_content(&ct, &resp.url, &body) && (200..300).contains(&resp.status) {
            return build_pdf_output(raw_url, resp.url, resp.status, ct, body, opts, captured_at);
        }

        // Direct image capture (252 §5.1).
        if is_image_content(&ct) && (200..300).contains(&resp.status) {
            return build_image_output(raw_url, resp.url, resp.status, ct, body, opts, captured_at);
        }

        if resp.status >= 400 {
            let code = if resp.status == 401 || resp.status == 403 {
                "login".to_owned()
            } else {
                format!("http_{}", resp.status)
            };
            return build_failed_output(
                &raw_url,
                opts,
                captured_at,
                &code,
                format!("HTTP {}", resp.status),
                resp.status,
            );
        }

        let html = String::from_utf8_lossy(&body).into_owned();
        (resp.url, resp.status, ct, CaptureVia::Fetch, Some(html))
    };

    let raw_html = html_opt.unwrap_or_default();
    let html_with_lazy = promote_lazy_images(&raw_html);
    let canonical =
        extract_canonical_link(&html_with_lazy, &final_url).unwrap_or_else(|| final_url.clone());
    let url_key = canonical_url_key(&canonical);
    let site = site_of_url(&final_url);

    // Wall detection (login wall / paywall, 252 §9.2).
    let parsed_final = Url::parse(&final_url).unwrap_or(parsed_url);
    let mut wall_why: Option<String> = None;
    let mut is_login_wall = false;
    if let Some(pw) = detect_paywall(&html_with_lazy) {
        wall_why = Some(pw);
    }

    // 1. Reader extraction.
    let reader = if opts.formats.reader {
        Some(
            extract_reader(
                &html_with_lazy,
                &final_url,
                opts.credentialed,
                Some(fetcher.clone()),
                &opts.cookie_policy,
            )
            .await,
        )
    } else {
        None
    };

    let prose_len = reader
        .as_ref()
        .map_or(0, |r| web::excerpt::prose_chars(&r.markdown));
    if let Some(issue) = web::fetch::issue::detect(
        status,
        &reqwest::header::HeaderMap::new(),
        &parsed_final,
        &html_with_lazy,
        prose_len,
    ) {
        match issue.kind {
            IssueKind::LoginRequired => {
                is_login_wall = true;
                wall_why = Some(format!(
                    "login wall ({}). Open it in a tile, sign in, and say archive this again.",
                    issue.detail
                ));
            }
            IssueKind::AccessChallenge | IssueKind::RateLimited if prose_len < 200 => {
                wall_why = Some(format!("blocked ({})", issue.detail));
            }
            _ => {}
        }
    }
    // Also check simple login-form heuristic when prose is thin (e.g. local fixture login wall).
    if !is_login_wall && prose_len < 250 && html_looks_like_login_wall(&html_with_lazy) {
        is_login_wall = true;
        wall_why = Some(
            "login wall (HTTP 200, login form). Open it in a tile, sign in, and say archive this again."
                .to_owned(),
        );
    }

    let mut title = String::new();
    let mut byline = None;
    let mut lang = None;
    let mut published = None;
    let mut modified = None;
    let mut excerpt = None;
    let mut words = 0u32;
    let mut reading_min = 0u32;
    let mut text_sha256 = None;
    let mut lead_img_bytes = None;

    if is_login_wall {
        formats.reader_md = FormatEntry::failed("login", wall_why.clone());
        formats.reader_html = FormatEntry::failed("login", wall_why.clone());
        formats.page_html = FormatEntry::failed("login", wall_why.clone());
        if opts.formats.shot {
            formats.shot = FormatEntry::failed("login", wall_why.clone());
        }
        if let Some(r) = reader {
            title = r.title.unwrap_or_default();
        }
    } else {
        if let Some(r) = reader {
            title = r.title.unwrap_or_default();
            byline = r.byline;
            lang = r.lang;
            published = r.published;
            modified = r.modified;
            excerpt = r.excerpt;
            words = r.words;
            reading_min = r.reading_min;
            lead_img_bytes = r.lead_image_bytes;

            if !r.markdown.trim().is_empty() {
                text_sha256 = Some(normalize_text_sha256(&r.markdown));
                let md_bytes = r.markdown.into_bytes();
                let (blob, sha) = hash_blob("md", &md_bytes);
                formats.reader_md = FormatEntry {
                    status: if wall_why.is_some() {
                        FormatStatus::partial()
                    } else {
                        FormatStatus::ok()
                    },
                    blob: Some(blob.clone()),
                    bytes: Some(md_bytes.len() as u64),
                    sha256: Some(sha.clone()),
                    reason: wall_why.clone(),
                    ..FormatEntry::default()
                };
                blobs.reader_md = Some((blob, md_bytes, sha));
            } else {
                formats.reader_md =
                    FormatEntry::failed("extract", Some("empty reader text".into()));
            }

            if !r.html.trim().is_empty() {
                let html_bytes = r.html.into_bytes();
                let (blob, sha) = hash_blob("html", &html_bytes);
                formats.reader_html = FormatEntry {
                    status: if r.skipped_images > 0 || wall_why.is_some() {
                        FormatStatus::partial()
                    } else {
                        FormatStatus::ok()
                    },
                    blob: Some(blob.clone()),
                    bytes: Some(html_bytes.len() as u64),
                    sha256: Some(sha.clone()),
                    skipped_assets: (r.skipped_images > 0).then_some(r.skipped_images),
                    ..FormatEntry::default()
                };
                blobs.reader_html = Some((blob, html_bytes, sha));
            } else {
                formats.reader_html =
                    FormatEntry::failed("extract", Some("empty reader html".into()));
            }
        }

        // 2. Single-file page via monolith.
        if opts.formats.page {
            if opts.over_budget {
                formats.page_html = FormatEntry::skipped(
                    "budget",
                    Some("engine archive.max_bytes exceeded".into()),
                );
            } else {
                match run_monolith_html(
                    html_with_lazy.clone(),
                    final_url.clone(),
                    fetcher.clone(),
                    &opts,
                )
                .await
                {
                    Ok((clean_html, mono_title, mut mono_skipped)) => {
                        if title.is_empty()
                            && let Some(t) = mono_title
                            && !t.trim().is_empty()
                        {
                            title = t.trim().to_owned();
                        }
                        let skipped_count = u32::try_from(mono_skipped.len()).unwrap_or(u32::MAX);
                        skipped.append(&mut mono_skipped);
                        let page_bytes = clean_html.into_bytes();
                        if page_bytes.len() > MAX_PAGE_HTML_BYTES {
                            formats.page_html = FormatEntry::skipped(
                                "size",
                                Some(format!(
                                    "page exceeds {} MB cap",
                                    MAX_PAGE_HTML_BYTES / (1024 * 1024)
                                )),
                            );
                        } else {
                            let (blob, sha) = hash_blob("html", &page_bytes);
                            formats.page_html = FormatEntry {
                                status: if skipped_count > 0 || wall_why.is_some() {
                                    FormatStatus::partial()
                                } else {
                                    FormatStatus::ok()
                                },
                                blob: Some(blob.clone()),
                                bytes: Some(page_bytes.len() as u64),
                                sha256: Some(sha.clone()),
                                skipped_assets: (skipped_count > 0).then_some(skipped_count),
                                ..FormatEntry::default()
                            };
                            blobs.page_html = Some((blob, page_bytes, sha));
                        }
                    }
                    Err(e) => {
                        formats.page_html = FormatEntry::failed("render", Some(e.to_string()));
                    }
                }
            }
        }

        // 3. Screenshot: Phase 1 captures screenshots from the tile only; URL captures mark pending.
        if opts.formats.shot {
            if opts.over_budget {
                formats.shot = FormatEntry::skipped(
                    "budget",
                    Some("engine archive.max_bytes exceeded".into()),
                );
            } else {
                formats.shot = FormatEntry::pending();
            }
        }

        // 4. Thumbnail from lead image if available.
        if opts.formats.thumb
            && let Some(src_bytes) = lead_img_bytes.as_deref()
            && let Some(thumb_jpg) = encode_thumbnail(src_bytes)
        {
            let (blob, sha) = hash_blob("jpg", &thumb_jpg);
            formats.thumb = FormatEntry {
                status: FormatStatus::ok(),
                blob: Some(blob.clone()),
                bytes: Some(thumb_jpg.len() as u64),
                sha256: Some(sha.clone()),
                w: Some(crate::budgets::THUMB_WIDTH),
                h: Some(crate::budgets::THUMB_HEIGHT),
                ..FormatEntry::default()
            };
            blobs.thumb = Some((blob, thumb_jpg, sha));
        }
    }

    if title.is_empty() {
        title = site.clone();
    }
    let links = extract_outbound_links(&html_with_lazy, &final_url, opts.credentialed, 60);

    let mut manifest = Manifest {
        v: 1,
        url: raw_url,
        final_url,
        canonical,
        url_key,
        title,
        site,
        byline,
        lang,
        published,
        modified,
        excerpt,
        words,
        reading_min,
        http: HttpMeta {
            status,
            content_type,
        },
        captured_at,
        engine: opts.engine,
        session: opts.session,
        source: opts.source,
        via,
        credentialed: opts.credentialed,
        formats,
        skipped,
        skipped_truncated: None,
        links,
        text_sha256,
        prev: opts.prev_snapshot,
        note: opts.note,
        why: wall_why,
    };
    let manifest_bytes = enforce_manifest_budget(&mut manifest)?;
    Ok(CaptureOutput {
        manifest,
        manifest_bytes,
        blobs,
    })
}

fn html_looks_like_login_wall(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let has_pw = lower.contains("type=\"password\"") || lower.contains("type='password'");
    let has_login_cue = lower.contains("sign in")
        || lower.contains("log in")
        || lower.contains("login")
        || lower.contains("please authenticate");
    has_pw && has_login_cue
}

fn build_pdf_output(
    raw_url: String,
    final_url: String,
    status: u16,
    content_type: String,
    body: Vec<u8>,
    opts: CaptureOptions,
    captured_at: String,
) -> anyhow::Result<CaptureOutput> {
    let url_key = canonical_url_key(&final_url);
    let site = site_of_url(&final_url);
    let title = Url::parse(&final_url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next_back())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| format!("{site} PDF"));

    let mut blobs = CaptureBlobs::default();
    let mut formats = Formats::default();
    let (pdf_blob, pdf_sha) = hash_blob("pdf", &body);
    formats.pdf = FormatEntry {
        status: FormatStatus::ok(),
        blob: Some(pdf_blob.clone()),
        bytes: Some(body.len() as u64),
        sha256: Some(pdf_sha.clone()),
        ..FormatEntry::default()
    };
    blobs.pdf = Some((pdf_blob, body.clone(), pdf_sha));

    let mut text_sha256 = None;
    let mut words = 0;
    let mut excerpt = None;
    if let Some(md) = extract_pdf_markdown(&body) {
        words = word_count(&md);
        excerpt = make_excerpt(&md, 400);
        text_sha256 = Some(normalize_text_sha256(&md));
        let html =
            sanitize_reader_html(&markdown_to_html(&md), opts.credentialed).unwrap_or_default();
        let md_bytes = md.into_bytes();
        let (md_blob, md_sha) = hash_blob("md", &md_bytes);
        formats.reader_md = FormatEntry {
            status: FormatStatus::ok(),
            blob: Some(md_blob.clone()),
            bytes: Some(md_bytes.len() as u64),
            sha256: Some(md_sha.clone()),
            ..FormatEntry::default()
        };
        blobs.reader_md = Some((md_blob, md_bytes, md_sha));
        if !html.is_empty() {
            let html_bytes = html.into_bytes();
            let (hb, hs) = hash_blob("html", &html_bytes);
            formats.reader_html = FormatEntry {
                status: FormatStatus::ok(),
                blob: Some(hb.clone()),
                bytes: Some(html_bytes.len() as u64),
                sha256: Some(hs.clone()),
                ..FormatEntry::default()
            };
            blobs.reader_html = Some((hb, html_bytes, hs));
        }
    }

    let mut manifest = Manifest {
        v: 1,
        url: raw_url,
        final_url: final_url.clone(),
        canonical: final_url,
        url_key,
        title,
        site,
        byline: None,
        lang: None,
        published: None,
        modified: None,
        excerpt,
        words,
        reading_min: reading_minutes(words),
        http: HttpMeta {
            status,
            content_type,
        },
        captured_at,
        engine: opts.engine,
        session: opts.session,
        source: opts.source,
        via: CaptureVia::Fetch,
        credentialed: opts.credentialed,
        formats,
        skipped: Vec::new(),
        skipped_truncated: None,
        links: Vec::new(),
        text_sha256,
        prev: opts.prev_snapshot,
        note: opts.note,
        why: None,
    };
    let manifest_bytes = enforce_manifest_budget(&mut manifest)?;
    Ok(CaptureOutput {
        manifest,
        manifest_bytes,
        blobs,
    })
}

fn build_image_output(
    raw_url: String,
    final_url: String,
    status: u16,
    content_type: String,
    body: Vec<u8>,
    opts: CaptureOptions,
    captured_at: String,
) -> anyhow::Result<CaptureOutput> {
    let url_key = canonical_url_key(&final_url);
    let site = site_of_url(&final_url);
    let title = Url::parse(&final_url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next_back())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| format!("{site} image"));

    let mut blobs = CaptureBlobs::default();
    let mut formats = Formats::default();
    let ext = image_ext_for(&content_type, &body);
    let (img_blob, img_sha) = hash_blob(ext, &body);
    formats.image = Some(FormatEntry {
        status: FormatStatus::ok(),
        blob: Some(img_blob.clone()),
        bytes: Some(body.len() as u64),
        sha256: Some(img_sha.clone()),
        ..FormatEntry::default()
    });
    if let Some(thumb) = encode_thumbnail(&body) {
        let (tb, ts) = hash_blob("jpg", &thumb);
        formats.thumb = FormatEntry {
            status: FormatStatus::ok(),
            blob: Some(tb.clone()),
            bytes: Some(thumb.len() as u64),
            sha256: Some(ts.clone()),
            w: Some(crate::budgets::THUMB_WIDTH),
            h: Some(crate::budgets::THUMB_HEIGHT),
            ..FormatEntry::default()
        };
        blobs.thumb = Some((tb, thumb, ts));
    }
    blobs.image = Some((img_blob, body, img_sha));

    let mut manifest = Manifest {
        v: 1,
        url: raw_url,
        final_url: final_url.clone(),
        canonical: final_url,
        url_key,
        title,
        site,
        byline: None,
        lang: None,
        published: None,
        modified: None,
        excerpt: None,
        words: 0,
        reading_min: 0,
        http: HttpMeta {
            status,
            content_type,
        },
        captured_at,
        engine: opts.engine,
        session: opts.session,
        source: opts.source,
        via: CaptureVia::Fetch,
        credentialed: opts.credentialed,
        formats,
        skipped: Vec::new(),
        skipped_truncated: None,
        links: Vec::new(),
        text_sha256: None,
        prev: opts.prev_snapshot,
        note: opts.note,
        why: None,
    };
    let manifest_bytes = enforce_manifest_budget(&mut manifest)?;
    Ok(CaptureOutput {
        manifest,
        manifest_bytes,
        blobs,
    })
}

fn build_failed_output(
    raw_url: &str,
    opts: CaptureOptions,
    captured_at: String,
    code: &str,
    why: String,
    http_status: u16,
) -> anyhow::Result<CaptureOutput> {
    let url_key = canonical_url_key(raw_url);
    let site = site_of_url(raw_url);
    let mut formats = Formats::default();
    if opts.formats.reader {
        formats.reader_md = FormatEntry::failed(code, Some(why.clone()));
        formats.reader_html = FormatEntry::failed(code, Some(why.clone()));
    }
    if opts.formats.page {
        formats.page_html = FormatEntry::failed(code, Some(why.clone()));
    }
    if opts.formats.shot {
        formats.shot = FormatEntry::failed(code, Some(why.clone()));
    }
    let mut manifest = Manifest {
        v: 1,
        url: raw_url.to_owned(),
        final_url: raw_url.to_owned(),
        canonical: raw_url.to_owned(),
        url_key,
        title: site.clone(),
        site,
        byline: None,
        lang: None,
        published: None,
        modified: None,
        excerpt: None,
        words: 0,
        reading_min: 0,
        http: HttpMeta {
            status: http_status,
            content_type: String::new(),
        },
        captured_at,
        engine: opts.engine,
        session: opts.session,
        source: opts.source,
        via: CaptureVia::Fetch,
        credentialed: opts.credentialed,
        formats,
        skipped: Vec::new(),
        skipped_truncated: None,
        links: Vec::new(),
        text_sha256: None,
        prev: opts.prev_snapshot,
        note: opts.note,
        why: Some(why),
    };
    let manifest_bytes = enforce_manifest_budget(&mut manifest)?;
    Ok(CaptureOutput {
        manifest,
        manifest_bytes,
        blobs: CaptureBlobs::default(),
    })
}

fn monolith_options(opts: &CaptureOptions) -> MonolithOptions {
    MonolithOptions {
        isolate: true,
        remove_js: true,
        ignore_errors: true,
        silent: true,
        max_asset_size: Some(opts.max_asset_bytes),
        max_total_size: Some(opts.max_total_asset_bytes),
        output_format: MonolithOutputFormat::HTML,
        timeout: 15,
        threads: 8,
        ..MonolithOptions::default()
    }
}

async fn run_monolith_html(
    html: String,
    url: String,
    fetcher: Arc<WebFetcher>,
    opts: &CaptureOptions,
) -> anyhow::Result<(String, Option<String>, Vec<SkippedAsset>)> {
    let handle = Handle::current();
    let mono_opts = monolith_options(opts);
    let credentialed = opts.credentialed;
    let adapter = Arc::new(
        TheuthFetcher::new(fetcher, handle, opts.cookie_policy.clone())
            .with_caps(opts.max_asset_bytes, opts.max_total_asset_bytes),
    );
    let adapter_for_run = adapter.clone();

    let res = tokio::time::timeout(
        Duration::from_secs(45),
        tokio::task::spawn_blocking(move || -> anyhow::Result<(String, Option<String>)> {
            let mut session = MonolithSession::new(None, None, mono_opts)
                .map_err(|e| anyhow::anyhow!("monolith session: {e}"))?;
            session.set_fetcher(adapter_for_run);
            let saved = create_monolithic_document_from_data(
                session,
                html.into_bytes(),
                Some("utf-8".to_owned()),
                Some(url),
            )
            .map_err(|e| anyhow::anyhow!("monolith: {e}"))?;
            let raw = String::from_utf8_lossy(&saved.data).into_owned();
            let clean = sanitize_page_html(&raw, credentialed)?;
            Ok((clean, saved.title))
        }),
    )
    .await
    .map_err(|_| anyhow::anyhow!("monolith timed out after 45 s"))??;

    let (clean, title) = res?;
    Ok((clean, title, adapter.skipped_assets()))
}

async fn run_monolith_capture(
    captured: CapturedPage,
    fetcher: Arc<WebFetcher>,
    opts: &CaptureOptions,
) -> anyhow::Result<(String, Vec<SkippedAsset>)> {
    let handle = Handle::current();
    let mono_opts = monolith_options(opts);
    let credentialed = opts.credentialed;
    let adapter = Arc::new(
        TheuthFetcher::new(fetcher, handle, opts.cookie_policy.clone())
            .with_caps(opts.max_asset_bytes, opts.max_total_asset_bytes),
    );
    let adapter_for_run = adapter.clone();

    let res = tokio::time::timeout(
        Duration::from_secs(45),
        tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
            let mut session = MonolithSession::new(None, None, mono_opts)
                .map_err(|e| anyhow::anyhow!("monolith session: {e}"))?;
            session.set_fetcher(adapter_for_run);
            let saved = create_monolithic_document_from_capture(session, captured)
                .map_err(|e| anyhow::anyhow!("monolith capture: {e}"))?;
            let raw = String::from_utf8_lossy(&saved.data).into_owned();
            sanitize_page_html(&raw, credentialed)
        }),
    )
    .await
    .map_err(|_| anyhow::anyhow!("monolith timed out after 45 s"))??;

    let clean = res?;
    Ok((clean, adapter.skipped_assets()))
}
