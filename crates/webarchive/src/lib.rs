//! Offline web page archiving pipeline (design doc 252).
//!
//! Produces a self-contained [`Manifest`] plus content-addressed format blobs:
//! - Reader (`reader.md` via `firecrawl_native::select_main` + `html-to-markdown-rs`,
//!   and `reader.html` via `dom_smoothie` with downscaled inlined images)
//! - Single-file HTML (`page.html` via `monolith` with [`fetcher::TheuthFetcher`])
//! - Full-page screenshot (`shot.jpg`, stitched from tile snapshots in Phase 1)
//! - Thumbnail (`thumb.jpg`, 640×400 JPEG)
//!
//! Every HTML format passes through [`sanitize`] (`lol_html`) before commit so no
//! scripts, event handlers, hidden inputs, form values, or credentialed tokens ever
//! enter an archive.

pub mod fetcher;
pub mod manifest;
pub mod pipeline;
pub mod reader;
pub mod sanitize;

pub use fetcher::{AssetCookiePolicy, TheuthFetcher};
pub use manifest::{
    CaptureSource, CaptureVia, FormatEntry, FormatStatus, Formats, HttpMeta, Manifest,
    OutboundLink, SkippedAsset, SnapshotStatus, archive_filename, canonical_url_key,
    enforce_manifest_budget, normalize_text_sha256,
};
pub use pipeline::{
    CaptureBlobs, CaptureInput, CaptureOptions, CaptureOutput, PrefetchedHtml, RequestedFormats,
    TileSnapshotInput, capture_page,
};
pub use reader::{
    ReaderExtraction, encode_thumbnail, extract_reader, stitch_tile_screenshots,
};
pub use sanitize::{
    STRICT_CSP, extract_outbound_links, inject_strict_csp, sanitize_page_html,
    sanitize_reader_html, strip_token_query_params,
};

/// Re-export of monolith's non-destructive DOM freeze script for `WebViewOp::Script` (252 §4.2).
pub const SNAPSHOT_SCRIPT: &str = monolith::SNAPSHOT_SCRIPT;

/// Hard budget constants from design doc 252 §5.1–§5.3 and §10.5.
pub mod budgets {
    /// Maximum serialized manifest size (64 KB).
    pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
    /// Maximum reader markdown text size (1 MiB).
    pub const MAX_READER_MD_BYTES: usize = 1024 * 1024;
    /// Maximum reader HTML size including inlined images (6 MB).
    pub const MAX_READER_HTML_BYTES: usize = 6 * 1024 * 1024;
    /// Maximum single-file page HTML size (25 MB, safely below artifact `MAX_BYTES` 32 MiB).
    pub const MAX_PAGE_HTML_BYTES: usize = 25 * 1024 * 1024;
    /// Maximum single subresource fetched by monolith (8 MB).
    pub const MAX_ASSET_BYTES: u64 = 8 * 1024 * 1024;
    /// Maximum cumulative subresources fetched per page (24 MB).
    pub const MAX_TOTAL_ASSET_BYTES: u64 = 24 * 1024 * 1024;
    /// Maximum single web font size (1 MB).
    pub const MAX_FONT_BYTES: u64 = 1024 * 1024;
    /// Maximum cumulative web font bytes per page (4 MB).
    pub const MAX_TOTAL_FONT_BYTES: u64 = 4 * 1024 * 1024;
    /// Maximum screenshot JPEG size (4 MB).
    pub const MAX_SHOT_BYTES: usize = 4 * 1024 * 1024;
    /// Maximum screenshot pixel height before truncation (16 384 px).
    pub const MAX_SHOT_HEIGHT: u32 = 16_384;
    /// Target screenshot CSS width (1280 px at 1×).
    pub const SHOT_WIDTH: u32 = 1280;
    /// Maximum thumbnail JPEG size (80 KB).
    pub const MAX_THUMB_BYTES: usize = 80 * 1024;
    /// Thumbnail width in pixels.
    pub const THUMB_WIDTH: u32 = 640;
    /// Thumbnail height in pixels.
    pub const THUMB_HEIGHT: u32 = 400;
    /// Reader inline image maximum long side in pixels.
    pub const READER_IMG_MAX_SIDE: u32 = 1600;
    /// Keep PNG as PNG in reader when under 200 KB (line art/diagrams).
    pub const READER_PNG_KEEP_CAP: usize = 200 * 1024;
    /// Maximum inflation ratio for compressed asset bodies (zip/gzip bomb guard).
    pub const MAX_INFLATE_RATIO: usize = 50;
}
