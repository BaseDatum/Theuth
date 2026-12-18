//! Web archive manifest schema, status derivation, URL keying and hashing (design doc 252 §6.2–§6.3).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::budgets::MAX_MANIFEST_BYTES;

/// Origin of a capture request (252 §6.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CaptureSource {
    /// Captured from a URL in chat or Library.
    #[default]
    Url,
    /// Captured from the user's open web view tile.
    Tile,
    /// Captured from a share sheet.
    Share,
    /// Captured as part of a URL batch.
    Batch,
    /// Imported from an external archive file.
    Import,
}

impl CaptureSource {
    /// Wire / SQLite spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Url => "url",
            Self::Tile => "tile",
            Self::Share => "share",
            Self::Batch => "batch",
            Self::Import => "import",
        }
    }
}

/// Mechanism that produced the DOM or bytes for a capture (252 §6.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CaptureVia {
    /// Plain HTTP fetch.
    #[default]
    Fetch,
    /// Headless obscura render.
    Obscura,
    /// Live DOM from the user's web view tile via `SNAPSHOT_SCRIPT`.
    TileDom,
    /// Live DOM from Safari Share Extension preprocessing.
    SafariDom,
    /// Direct upload / import.
    Upload,
}

/// HTTP response summary stored in the manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct HttpMeta {
    /// HTTP status code (e.g. `200`).
    pub status: u16,
    /// Raw `Content-Type` header value.
    pub content_type: String,
}

/// Per-format status string (`ok`, `partial`, `pending`, `skipped:<why>`, `failed:<why>`, `off`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct FormatStatus(pub String);

impl FormatStatus {
    /// Format completed cleanly.
    #[must_use]
    pub fn ok() -> Self {
        Self("ok".to_owned())
    }

    /// Format saved with some skipped assets.
    #[must_use]
    pub fn partial() -> Self {
        Self("partial".to_owned())
    }

    /// Format is still being captured or awaits a desktop/app render.
    #[must_use]
    pub fn pending() -> Self {
        Self("pending".to_owned())
    }

    /// Format was not requested.
    #[must_use]
    pub fn off() -> Self {
        Self("off".to_owned())
    }

    /// Format skipped for a known reason (`budget`, `size`, `policy`).
    #[must_use]
    pub fn skipped(why: &str) -> Self {
        Self(format!("skipped:{why}"))
    }

    /// Format failed for a known reason (`timeout`, `login`, `paywall`, `blocked`, `http_<code>`, `render`, `extract`).
    #[must_use]
    pub fn failed(why: &str) -> Self {
        Self(format!("failed:{why}"))
    }

    /// Whether this format is usable (`ok` or `partial`).
    #[must_use]
    pub fn is_usable(&self) -> bool {
        self.0 == "ok" || self.0 == "partial"
    }

    /// Whether this format is `ok`.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.0 == "ok"
    }

    /// Whether this format is `pending`.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.0 == "pending"
    }

    /// Whether this format is `failed:*`.
    #[must_use]
    pub fn is_failed(&self) -> bool {
        self.0.starts_with("failed:")
    }

    /// Whether this format is `skipped:*`.
    #[must_use]
    pub fn is_skipped(&self) -> bool {
        self.0.starts_with("skipped:")
    }
}

/// One captured format entry inside [`Formats`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct FormatEntry {
    /// Format status (`ok`, `partial`, `pending`, `skipped:<why>`, `failed:<why>`, `off`).
    pub status: FormatStatus,
    /// Content-addressed blob filename under `<data_dir>/artifacts/` (e.g. `a1b2….html`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    /// Blob byte size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Full SHA-256 hex digest of the blob bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Number of subresources skipped when building `page_html` or `reader_html`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_assets: Option<u32>,
    /// Pixel width (screenshots / thumbnails).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    /// Pixel height (screenshots / thumbnails).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
    /// True if a full-page screenshot was truncated at 16 384 px.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    /// Renderer label (e.g. `tile`, `wkwebview`, `obscura (approximate)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renderer: Option<String>,
    /// Optional human-readable detail for partial/failed/skipped formats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl FormatEntry {
    /// Create an `off` entry.
    #[must_use]
    pub fn off() -> Self {
        Self {
            status: FormatStatus::off(),
            ..Self::default()
        }
    }

    /// Create a `pending` entry.
    #[must_use]
    pub fn pending() -> Self {
        Self {
            status: FormatStatus::pending(),
            ..Self::default()
        }
    }

    /// Create a `skipped:<why>` entry.
    #[must_use]
    pub fn skipped(why: &str, reason: Option<String>) -> Self {
        Self {
            status: FormatStatus::skipped(why),
            reason,
            ..Self::default()
        }
    }

    /// Create a `failed:<why>` entry.
    #[must_use]
    pub fn failed(why: &str, reason: Option<String>) -> Self {
        Self {
            status: FormatStatus::failed(why),
            reason,
            ..Self::default()
        }
    }
}

/// Every format slot in a snapshot manifest (252 §6.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Formats {
    /// Reader markdown (`reader.md`).
    pub reader_md: FormatEntry,
    /// Reader HTML with downscaled inlined images (`reader.html`).
    pub reader_html: FormatEntry,
    /// Single-file HTML produced by monolith (`page.html`).
    pub page_html: FormatEntry,
    /// Full-page screenshot (`shot.jpg`).
    pub shot: FormatEntry,
    /// Thumbnail (`thumb.jpg`).
    pub thumb: FormatEntry,
    /// PDF (on-demand, or direct PDF URL capture).
    #[serde(default = "FormatEntry::off")]
    pub pdf: FormatEntry,
    /// WARC archive (phase 3).
    #[serde(default = "FormatEntry::off")]
    pub warc: FormatEntry,
    /// Direct image capture when the URL itself is an image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<FormatEntry>,
}

impl Default for Formats {
    fn default() -> Self {
        Self {
            reader_md: FormatEntry::off(),
            reader_html: FormatEntry::off(),
            page_html: FormatEntry::off(),
            shot: FormatEntry::off(),
            thumb: FormatEntry::off(),
            pdf: FormatEntry::off(),
            warc: FormatEntry::off(),
            image: None,
        }
    }
}

impl Formats {
    /// All non-empty blob filenames referenced by this snapshot.
    #[must_use]
    pub fn blob_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        for entry in [
            &self.reader_md,
            &self.reader_html,
            &self.page_html,
            &self.shot,
            &self.thumb,
            &self.pdf,
            &self.warc,
        ] {
            if let Some(blob) = &entry.blob
                && !blob.is_empty()
            {
                out.push(blob.clone());
            }
        }
        if let Some(img) = &self.image
            && let Some(blob) = &img.blob
            && !blob.is_empty()
        {
            out.push(blob.clone());
        }
        out
    }

    /// Total byte size across all captured format blobs.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        let mut total = 0u64;
        for entry in [
            &self.reader_md,
            &self.reader_html,
            &self.page_html,
            &self.shot,
            &self.thumb,
            &self.pdf,
            &self.warc,
        ] {
            total = total.saturating_add(entry.bytes.unwrap_or(0));
        }
        if let Some(img) = &self.image {
            total = total.saturating_add(img.bytes.unwrap_or(0));
        }
        total
    }
}

/// Whole-snapshot derived status (252 §6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SnapshotStatus {
    /// Reader and page (or direct PDF/image) are both `ok`.
    Ok,
    /// At least one primary format succeeded (or succeeded with skipped assets).
    Partial,
    /// Capture is still in progress.
    Pending,
    /// Neither reader nor page succeeded.
    Failed,
}

impl SnapshotStatus {
    /// Wire / SQLite spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Pending => "pending",
            Self::Failed => "failed",
        }
    }
}

/// One asset skipped during single-file or reader capture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SkippedAsset {
    /// Asset URL.
    pub url: String,
    /// Coarse kind (`image`, `font`, `media`, `style`, `other`).
    pub kind: String,
    /// Reported byte size if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Reason (`max_asset_size`, `max_total_size`, `font_cap`, `blocked`, `timeout`, `inflate_limit`, etc.).
    pub why: String,
}

/// An outbound link extracted at capture time for the viewer side rail (252 §10.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct OutboundLink {
    /// Anchor text (trimmed, capped).
    pub text: String,
    /// Absolute `http(s)` URL (token query parameters stripped on credentialed captures).
    pub url: String,
}

/// The `v: 1` manifest stored as the `Kind::WebArchive` artifact's own JSON blob (252 §6.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Manifest {
    /// Schema version (`1`).
    pub v: u32,
    /// Requested URL.
    pub url: String,
    /// Final URL after redirects.
    pub final_url: String,
    /// Canonical URL (`<link rel="canonical">` if valid, else `final_url`).
    pub canonical: String,
    /// Canonical URL identity key (`web::url::canonicalize`).
    pub url_key: String,
    /// Page / article title.
    pub title: String,
    /// Display site / host (e.g. `lwn.net`).
    pub site: String,
    /// Author / byline if detected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byline: Option<String>,
    /// BCP 47 language code if detected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Published timestamp (ISO-8601 / RFC 3339) if detected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    /// Modified timestamp if detected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    /// Excerpt (≤ 400 chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    /// Word count of reader text.
    #[serde(default)]
    pub words: u32,
    /// Estimated reading time in minutes (at 230 wpm, min 1 when `words > 0`).
    #[serde(default)]
    pub reading_min: u32,
    /// HTTP metadata from the fetch.
    pub http: HttpMeta,
    /// RFC 3339 capture timestamp.
    pub captured_at: String,
    /// Capturing engine id.
    pub engine: String,
    /// Owning session id (when captured in a chat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Capture source (`url`, `tile`, `share`, `batch`, `import`).
    pub source: CaptureSource,
    /// Capture mechanism (`fetch`, `obscura`, `tile_dom`, `safari_dom`, `upload`).
    pub via: CaptureVia,
    /// Whether the shared browser profile's cookies or a signed-in tile session were used.
    #[serde(default)]
    pub credentialed: bool,
    /// Per-format status and blob references.
    pub formats: Formats,
    /// Subresources skipped during capture.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedAsset>,
    /// Number of additional skipped assets truncated to stay inside the 64 KB manifest cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_truncated: Option<u32>,
    /// Outbound links extracted from the page for the side rail.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<OutboundLink>,
    /// SHA-256 hex digest of whitespace-normalised `reader.md` for change detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_sha256: Option<String>,
    /// Previous snapshot's manifest artifact id for this `url_key`, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
    /// Optional user note from chat or the share sheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Optional wall/failure diagnosis surfaced to the UI and agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

impl Manifest {
    /// Derive the whole-snapshot status per design doc 252 §6.2:
    /// - `pending` while reader or page is `pending` (note: an optional `shot` left
    ///   `pending` on a headless/URL capture does not block reader+page from being `ok`)
    /// - for direct PDF or image captures: `ok` when that format is `ok`
    /// - for HTML captures: `ok` when reader and page are both `ok`; `partial` when one
    ///   of them is `ok`/`partial` (or either is `partial`); `failed` when neither is usable.
    #[must_use]
    pub fn derived_status(&self) -> SnapshotStatus {
        if self.formats.reader_md.status.is_pending() || self.formats.page_html.status.is_pending()
        {
            return SnapshotStatus::Pending;
        }
        if self.formats.pdf.status.is_ok() && self.formats.page_html.status == FormatStatus::off() {
            return SnapshotStatus::Ok;
        }
        if self
            .formats
            .image
            .as_ref()
            .is_some_and(|e| e.status.is_ok())
            && self.formats.page_html.status == FormatStatus::off()
        {
            return SnapshotStatus::Ok;
        }
        let reader_ok = self.formats.reader_md.status.is_ok();
        let page_ok = self.formats.page_html.status.is_ok();
        let reader_usable = self.formats.reader_md.status.is_usable();
        let page_usable = self.formats.page_html.status.is_usable();
        if reader_ok && page_ok && self.why.is_none() {
            SnapshotStatus::Ok
        } else if reader_usable || page_usable {
            SnapshotStatus::Partial
        } else {
            SnapshotStatus::Failed
        }
    }

    /// Return a copy of this manifest stripped of internal blob filenames for `archive_read(format="meta")`.
    #[must_use]
    pub fn redacted_meta(&self) -> serde_json::Value {
        let mut copy = self.clone();
        copy.formats.reader_md.blob = None;
        copy.formats.reader_html.blob = None;
        copy.formats.page_html.blob = None;
        copy.formats.shot.blob = None;
        copy.formats.thumb.blob = None;
        copy.formats.pdf.blob = None;
        copy.formats.warc.blob = None;
        if let Some(img) = &mut copy.formats.image {
            img.blob = None;
        }
        serde_json::to_value(copy).unwrap_or(serde_json::Value::Null)
    }
}

/// Canonical URL identity key using `web::url::canonicalize`, hashed to a short stable hex key
/// or returned directly as the canonical string (252 §6.2–§6.3).
///
/// Uses `sha256(canonical.key)[..16]` hex so `url_key` is fixed-length, index-friendly, and
/// identical across `?utm_*` and trailing-slash variants.
#[must_use]
pub fn canonical_url_key(url: &str) -> String {
    let key = web::url::canonical_key(url);
    let digest = Sha256::digest(key.as_bytes());
    hex::encode(&digest[..16])
}

/// SHA-256 hex digest of whitespace-normalised text for snapshot change detection (252 §6.2–§6.3).
#[must_use]
pub fn normalize_text_sha256(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    for (i, word) in text.split_whitespace().enumerate() {
        if i > 0 {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }
    let digest = Sha256::digest(normalized.as_bytes());
    hex::encode(digest)
}

/// Deterministic artifact name `<site>-<slug>.webarchive.json` (252 §6.1).
#[must_use]
pub fn archive_filename(url: &str, title: &str) -> String {
    let site = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .map(|h| h.strip_prefix("www.").unwrap_or(&h).to_owned())
        .unwrap_or_else(|| "page".to_owned());
    let site_slug = slugify(&site, 28);
    let title_slug = slugify(title, 44);
    if title_slug.is_empty() {
        format!("{site_slug}.webarchive.json")
    } else {
        format!("{site_slug}-{title_slug}.webarchive.json")
    }
}

fn slugify(raw: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if out.len() >= max_len {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Serialise `manifest` to JSON, enforcing the 64 KB hard cap (252 §10.5) by truncating
/// `links` and `skipped` (recording `skipped_truncated`) if necessary.
pub fn enforce_manifest_budget(manifest: &mut Manifest) -> anyhow::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(manifest)?;
    if bytes.len() <= MAX_MANIFEST_BYTES {
        return Ok(bytes);
    }
    // Trim outbound links first.
    while bytes.len() > MAX_MANIFEST_BYTES && !manifest.links.is_empty() {
        let next_len = manifest.links.len() / 2;
        manifest.links.truncate(next_len);
        bytes = serde_json::to_vec(manifest)?;
    }
    // Then trim skipped assets and record how many were dropped.
    let mut dropped = manifest.skipped_truncated.unwrap_or(0);
    while bytes.len() > MAX_MANIFEST_BYTES && !manifest.skipped.is_empty() {
        let remove = (manifest.skipped.len() / 2).max(1);
        let new_len = manifest.skipped.len().saturating_sub(remove);
        dropped = dropped.saturating_add(u32::try_from(remove).unwrap_or(u32::MAX));
        manifest.skipped.truncate(new_len);
        manifest.skipped_truncated = Some(dropped);
        bytes = serde_json::to_vec(manifest)?;
    }
    // Last resort: shorten excerpt / note.
    if bytes.len() > MAX_MANIFEST_BYTES {
        if let Some(ex) = &mut manifest.excerpt {
            *ex = ex.chars().take(200).collect();
        }
        bytes = serde_json::to_vec(manifest)?;
    }
    anyhow::ensure!(
        bytes.len() <= MAX_MANIFEST_BYTES,
        "manifest exceeds {MAX_MANIFEST_BYTES} byte cap ({} bytes)",
        bytes.len()
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest() -> Manifest {
        Manifest {
            v: 1,
            url: "https://lwn.net/Articles/1001234/?utm_source=rss".into(),
            final_url: "https://lwn.net/Articles/1001234/".into(),
            canonical: "https://lwn.net/Articles/1001234/".into(),
            url_key: canonical_url_key("https://lwn.net/Articles/1001234/"),
            title: "Why the borrow checker rejects this loop".into(),
            site: "lwn.net".into(),
            byline: Some("Jonathan Corbet".into()),
            lang: Some("en".into()),
            published: Some("2026-12-16T00:00:00Z".into()),
            modified: None,
            excerpt: Some("Two-phase borrows were meant to…".into()),
            words: 2140,
            reading_min: 9,
            http: HttpMeta {
                status: 200,
                content_type: "text/html; charset=utf-8".into(),
            },
            captured_at: "2026-12-18T01:12:07Z".into(),
            engine: "333".into(),
            session: Some("01a1".into()),
            source: CaptureSource::Tile,
            via: CaptureVia::TileDom,
            credentialed: true,
            formats: Formats {
                reader_md: FormatEntry {
                    status: FormatStatus::ok(),
                    blob: Some("a1b2c3d4e5f60718.md".into()),
                    bytes: Some(14210),
                    sha256: Some("abc".into()),
                    ..FormatEntry::default()
                },
                reader_html: FormatEntry {
                    status: FormatStatus::ok(),
                    blob: Some("c3d4e5f60718a1b2.html".into()),
                    bytes: Some(38411),
                    sha256: Some("def".into()),
                    ..FormatEntry::default()
                },
                page_html: FormatEntry {
                    status: FormatStatus::ok(),
                    blob: Some("e5f60718a1b2c3d4.html".into()),
                    bytes: Some(1_930_112),
                    sha256: Some("ghi".into()),
                    skipped_assets: Some(2),
                    ..FormatEntry::default()
                },
                shot: FormatEntry {
                    status: FormatStatus::ok(),
                    blob: Some("0718a1b2c3d4e5f6.jpg".into()),
                    bytes: Some(412_003),
                    w: Some(1280),
                    h: Some(9120),
                    truncated: Some(false),
                    renderer: Some("tile".into()),
                    ..FormatEntry::default()
                },
                thumb: FormatEntry {
                    status: FormatStatus::ok(),
                    blob: Some("2930a1b2c3d4e5f6.jpg".into()),
                    bytes: Some(31877),
                    ..FormatEntry::default()
                },
                pdf: FormatEntry::off(),
                warc: FormatEntry::off(),
                image: None,
            },
            skipped: vec![SkippedAsset {
                url: "https://lwn.net/clip.mp4".into(),
                kind: "media".into(),
                bytes: Some(48_211_000),
                why: "max_asset_size".into(),
            }],
            skipped_truncated: None,
            links: vec![OutboundLink {
                text: "Polonius".into(),
                url: "https://rust-lang.github.io/polonius/".into(),
            }],
            text_sha256: Some(normalize_text_sha256("Two-phase   borrows\n\twere meant")),
            prev: Some("7f3e".into()),
            note: Some("remind me Friday".into()),
            why: None,
        }
    }

    #[test]
    fn manifest_round_trip_and_derived_status() {
        let m = sample_manifest();
        let json = serde_json::to_string(&m).unwrap();
        let decoded: Manifest = serde_json::from_str(&json).unwrap();
        assert_eq!(m, decoded);
        assert_eq!(m.derived_status(), SnapshotStatus::Ok);
        assert_eq!(m.formats.blob_names().len(), 5);

        let meta = m.redacted_meta();
        assert!(meta["formats"]["reader_md"].get("blob").is_none());
        assert!(meta["formats"]["page_html"].get("blob").is_none());
    }

    #[test]
    fn canonical_url_key_dedupes_tracking_and_trailing_slash() {
        let a =
            canonical_url_key("https://LWN.net/Articles/1001234/?utm_source=rss&utm_medium=web");
        let b = canonical_url_key("https://lwn.net/Articles/1001234#comments");
        let c = canonical_url_key("https://lwn.net/Articles/1001234/?fbclid=xyz");
        assert_eq!(a, b);
        assert_eq!(b, c);
        assert_eq!(a.len(), 32);
    }

    #[test]
    fn unchanged_detection_ignores_whitespace_differences() {
        let h1 = normalize_text_sha256("Hello   world\n\nThis is\ta test.");
        let h2 = normalize_text_sha256("  Hello world This is a test.  ");
        let h3 = normalize_text_sha256("Hello world This is a different test.");
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
    }

    #[test]
    fn manifest_budget_truncates_skipped_and_links_under_64kb() {
        let mut m = sample_manifest();
        for i in 0..1000 {
            m.skipped.push(SkippedAsset {
                url: format!("https://cdn.example.com/very/long/path/asset-{i:04}.bin"),
                kind: "other".into(),
                bytes: Some(9_000_000),
                why: "max_asset_size".into(),
            });
        }
        let bytes = enforce_manifest_budget(&mut m).unwrap();
        assert!(bytes.len() <= MAX_MANIFEST_BYTES);
        assert!(m.skipped_truncated.unwrap_or(0) > 0);
    }

    #[test]
    fn derived_status_cases() {
        let mut m = sample_manifest();
        m.formats.page_html = FormatEntry::failed("timeout", None);
        assert_eq!(m.derived_status(), SnapshotStatus::Partial);

        m.formats.reader_md = FormatEntry::failed("login", None);
        assert_eq!(m.derived_status(), SnapshotStatus::Failed);

        m.formats.page_html = FormatEntry::pending();
        assert_eq!(m.derived_status(), SnapshotStatus::Pending);
    }

    #[test]
    fn archive_filename_is_clean() {
        assert_eq!(
            archive_filename(
                "https://www.lwn.net/Articles/1/",
                "Why the Borrow Checker Rejects!"
            ),
            "lwn-net-why-the-borrow-checker-rejects.webarchive.json"
        );
    }
}
