//! Web Archive viewer UI types, strict sandbox CSP helpers, HTML/Markdown utilities,
//! and formatting functions ported from `crates/desktop/ui/src/components/webarchive/types.ts`.
//!
//! Owned by lane `viewer-webarchive`.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use rune::Color;

use crate::theme::Tok;
use crate::viewers::webarchive::ArchiveViewerTab;
use crate::wire::types::{CaptureVia, FormatEntry, Formats, WebArchiveFormatPayload};

/// Authoritative no-script, no-network CSP for archived HTML views (design doc 252 §10.1).
pub const STRICT_WEBARCHIVE_CSP: &str = "default-src 'none'; img-src data:; media-src data:; font-src data:; style-src 'unsafe-inline' data:; frame-src data:; form-action 'none'; base-uri 'none'";

/// Mobile large-page guard threshold (8 MiB, design doc 252 §8.4).
pub const MOBILE_LARGE_PAGE_BYTES: u64 = 8 * 1024 * 1024;

/// Format keys recognized by `web_archive_read_format`.
pub const FORMAT_READER_HTML: &str = "reader_html";
pub const FORMAT_READER_MD: &str = "reader_md";
pub const FORMAT_PAGE_HTML: &str = "page_html";
pub const FORMAT_SHOT: &str = "shot";
pub const FORMAT_THUMB: &str = "thumb";
pub const FORMAT_PDF: &str = "pdf";
pub const FORMAT_IMAGE: &str = "image";

/// Frozen public format tab enum mirroring the viewer's segmented tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveFormatTab {
    #[default]
    Reader,
    Html,
    Screenshot,
    Links,
    Metadata,
    Raw,
}

impl From<ArchiveViewerTab> for ArchiveFormatTab {
    fn from(tab: ArchiveViewerTab) -> Self {
        match tab {
            ArchiveViewerTab::Reader => Self::Reader,
            ArchiveViewerTab::Page => Self::Html,
            ArchiveViewerTab::Shot => Self::Screenshot,
            ArchiveViewerTab::Links => Self::Links,
            ArchiveViewerTab::Meta => Self::Metadata,
            ArchiveViewerTab::Text => Self::Raw,
        }
    }
}

impl From<ArchiveFormatTab> for ArchiveViewerTab {
    fn from(tab: ArchiveFormatTab) -> Self {
        match tab {
            ArchiveFormatTab::Reader => Self::Reader,
            ArchiveFormatTab::Html => Self::Page,
            ArchiveFormatTab::Screenshot => Self::Shot,
            ArchiveFormatTab::Links => Self::Links,
            ArchiveFormatTab::Metadata => Self::Meta,
            ArchiveFormatTab::Raw => Self::Text,
        }
    }
}

impl ArchiveFormatTab {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Reader => "Reader",
            Self::Html => "Original page",
            Self::Screenshot => "Screenshot",
            Self::Links => "Links",
            Self::Metadata => "Metadata",
            Self::Raw => "Raw",
        }
    }
}

/// Which raw representation is shown inside the `Raw` (`ArchiveViewerTab::Text`) tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RawFormatSource {
    #[default]
    PageHtml,
    ReaderHtml,
    ReaderMd,
    ManifestJson,
}

impl RawFormatSource {
    pub const ALL: [Self; 4] = [
        Self::PageHtml,
        Self::ReaderHtml,
        Self::ReaderMd,
        Self::ManifestJson,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::PageHtml => "Page HTML",
            Self::ReaderHtml => "Reader HTML",
            Self::ReaderMd => "Reader Markdown",
            Self::ManifestJson => "Manifest JSON",
        }
    }

    pub const fn syntax_lang(self) -> &'static str {
        match self {
            Self::PageHtml | Self::ReaderHtml => "html",
            Self::ReaderMd => "markdown",
            Self::ManifestJson => "json",
        }
    }

    pub const fn rpc_format(self) -> Option<&'static str> {
        match self {
            Self::PageHtml => Some(FORMAT_PAGE_HTML),
            Self::ReaderHtml => Some(FORMAT_READER_HTML),
            Self::ReaderMd => Some(FORMAT_READER_MD),
            Self::ManifestJson => None,
        }
    }
}

/// Transient toast notice tone shown inside the archive viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastTone {
    Info,
    Success,
    Error,
}

/// Transient toast notice payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveToast {
    pub tone: ToastTone,
    pub message: String,
}

/// Target of the delete confirmation dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeleteTarget {
    Archive,
    Snapshot(String),
}

/// Parsed URL segments for the read-only monospace URL bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlParts {
    pub proto: String,
    pub host: String,
    pub rest: String,
    pub is_https: bool,
}

/// Split a display URL into `(proto, host, rest)` matching `WebArchiveViewer.tsx`.
pub fn split_display_url(display_url: &str, fallback_site: &str) -> UrlParts {
    let trimmed = display_url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let is_https = lower.starts_with("https://");
    if let Some(scheme_end) = trimmed.find("://") {
        let proto_end = scheme_end + 3;
        let proto = trimmed[..proto_end].to_owned();
        let after = &trimmed[proto_end..];
        let host_end = after
            .find(['/', '?', '#'])
            .unwrap_or(after.len());
        let host = after[..host_end].to_owned();
        let rest = after[host_end..].to_owned();
        UrlParts {
            proto,
            host,
            rest,
            is_https,
        }
    } else {
        UrlParts {
            proto: String::new(),
            host: fallback_site.to_owned(),
            rest: trimmed.to_owned(),
            is_https,
        }
    }
}

/// Returns true only for `http://` or `https://` URLs.
pub fn is_http_url(url: &str) -> bool {
    let t = url.trim();
    t.len() >= 7
        && (t[..7].eq_ignore_ascii_case("http://")
            || (t.len() >= 8 && t[..8].eq_ignore_ascii_case("https://")))
}

/// Deterministic site badge colour from `--chart-1..6` matching `siteBadgeColor` in `types.ts`.
pub fn site_badge_color(t: &Tok, site: &str) -> Color {
    let palette = [
        t.chart_1, t.chart_2, t.chart_3, t.chart_4, t.chart_5, t.chart_6,
    ];
    let mut hash: u32 = 0;
    for ch in site.encode_utf16() {
        hash = hash.wrapping_mul(31).wrapping_add(u32::from(ch));
    }
    palette[(hash as usize) % palette.len()]
}

/// Leading monogram character for a site host matching `siteInitial` in `types.ts`.
pub fn site_initial(site: &str) -> String {
    let trimmed = site.trim();
    let clean = if trimmed.len() >= 4 && trimmed[..4].eq_ignore_ascii_case("www.") {
        &trimmed[4..]
    } else {
        trimmed
    };
    clean
        .trim()
        .chars()
        .next()
        .unwrap_or('W')
        .to_uppercase()
        .collect()
}

/// True when a format entry has status `"ok"` or `"partial"` (`isFormatUsable` in `types.ts`).
pub fn is_format_usable(entry: Option<&FormatEntry>) -> bool {
    matches!(
        entry.map(|e| e.status.as_str()),
        Some("ok") | Some("partial")
    )
}

/// Count usable formats on a snapshot (`countUsableFormats` in `types.ts`).
pub fn count_usable_formats(formats: &Formats) -> usize {
    let mut n = 0;
    if is_format_usable(Some(&formats.reader_md)) {
        n += 1;
    }
    if is_format_usable(Some(&formats.page_html)) {
        n += 1;
    }
    if is_format_usable(Some(&formats.shot)) {
        n += 1;
    }
    if is_format_usable(Some(&formats.thumb)) {
        n += 1;
    }
    if is_format_usable(Some(&formats.pdf)) {
        n += 1;
    }
    if is_format_usable(formats.image.as_ref()) {
        n += 1;
    }
    n
}

/// Format byte sizes matching `fmtBytes` in `lib/files.ts`.
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        let kb = bytes as f64 / 1024.0;
        if kb >= 100.0 {
            format!("{kb:.0} KB")
        } else {
            format!("{kb:.1} KB")
        }
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

/// Format a Unix timestamp (seconds or ms) matching `formatArchiveDate` in `types.ts`:
/// `"Today HH:MM"`, `"Yesterday"`, or `"Mon D"`.
pub fn format_archive_date(unix_ts: i64) -> String {
    if unix_ts <= 0 {
        return String::new();
    }
    let secs = if unix_ts > 1_000_000_000_000 {
        unix_ts / 1000
    } else {
        unix_ts
    };
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(secs);

    let target_day = secs.div_euclid(86_400);
    let now_day = now_secs.div_euclid(86_400);

    if target_day == now_day {
        let secs_of_day = secs.rem_euclid(86_400);
        let hour = secs_of_day / 3600;
        let minute = (secs_of_day % 3600) / 60;
        return format!("Today {hour:02}:{minute:02}");
    }
    if target_day + 1 == now_day {
        return "Yesterday".to_owned();
    }

    let (_y, m, d) = civil_from_days(target_day);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon = MONTHS
        .get((m.saturating_sub(1)) as usize)
        .copied()
        .unwrap_or("Jan");
    format!("{mon} {d}")
}

/// Howard Hinnant `civil_from_days` algorithm (UTC calendar date from days since 1970-01-01).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

/// Human-readable label for snapshot `source` field.
pub fn capture_source_label(source: &str) -> &str {
    match source {
        "tile" => "web view tile",
        "" => "url",
        other => other,
    }
}

/// Human-readable label for manifest `via` capture mechanism.
pub fn capture_via_label(via: CaptureVia) -> &'static str {
    match via {
        CaptureVia::Fetch => "HTTP fetch",
        CaptureVia::Obscura => "Headless browser (obscura)",
        CaptureVia::TileDom => "Live web view tile DOM",
        CaptureVia::SafariDom => "Safari Share Extension DOM",
        CaptureVia::Upload => "Direct upload / import",
    }
}

/// Scoped cache key for `ArchiveOpenRecord::formats` per `(snapshot_id, format)`.
pub fn format_cache_key(snapshot_id: Option<&str>, format: &str) -> String {
    match snapshot_id.filter(|s| !s.is_empty()) {
        Some(snap) => format!("{snap}:{format}"),
        None => format!("latest:{format}"),
    }
}

/// Look up a cached format payload by `(snapshot_id, format)`, falling back to bare `format`
/// keys so deterministic headless fixtures seeded with `"reader_md"` / `"page_html"` work.
pub fn lookup_cached_format<'a>(
    formats: &'a BTreeMap<String, WebArchiveFormatPayload>,
    snapshot_id: Option<&str>,
    format: &str,
) -> Option<&'a WebArchiveFormatPayload> {
    let scoped = format_cache_key(snapshot_id, format);
    formats
        .get(&scoped)
        .or_else(|| formats.get(format))
        .or_else(|| {
            if snapshot_id.is_some() {
                formats.get(&format!("latest:{format}"))
            } else {
                None
            }
        })
}

/// Decode standard base64 bytes (ignoring ASCII whitespace) using the `base64` crate.
pub fn decode_base64_bytes(input: &str) -> Result<Vec<u8>, String> {
    let compact: String = input
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact.as_bytes())
        .map_err(|e| format!("base64 decode error: {e}"))
}

/// Ensure archived `page.html` rendered inside a web view always carries [`STRICT_WEBARCHIVE_CSP`]
/// as its sole `Content-Security-Policy` meta tag (port of `buildSandboxedSrcDoc` in `types.ts`).
pub fn build_sandboxed_srcdoc(html: &str) -> String {
    let meta = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{STRICT_WEBARCHIVE_CSP}\">"
    );
    let stripped = strip_csp_meta_tags(html);
    if let Some(pos) = find_head_open_tag_end(&stripped) {
        let mut out = String::with_capacity(stripped.len() + meta.len());
        out.push_str(&stripped[..pos]);
        out.push_str(&meta);
        out.push_str(&stripped[pos..]);
        out
    } else {
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\">{meta}</head><body>{stripped}</body></html>"
        )
    }
}

/// Sandboxed HTML document with optional CSS page zoom (`50..=200`%).
pub fn build_sandboxed_srcdoc_with_zoom(html: &str, zoom_pct: u32) -> String {
    let doc = build_sandboxed_srcdoc(html);
    if zoom_pct == 100 {
        return doc;
    }
    let clamped = zoom_pct.clamp(50, 200);
    let style_tag = format!("<style data-theuth-zoom>html{{zoom:{clamped}%;}}</style>");
    if let Some(pos) = find_head_open_tag_end(&doc) {
        let mut out = String::with_capacity(doc.len() + style_tag.len());
        out.push_str(&doc[..pos]);
        out.push_str(&style_tag);
        out.push_str(&doc[pos..]);
        out
    } else {
        format!("{style_tag}{doc}")
    }
}

/// Strip any pre-existing `<meta ... http-equiv="content-security-policy" ...>` tag.
fn strip_csp_meta_tags(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0;

    while let Some(rel) = lower[cursor..].find("<meta") {
        let start = cursor + rel;
        let after_meta = start + 5;
        let boundary_ok = lower
            .as_bytes()
            .get(after_meta)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if !boundary_ok {
            out.push_str(&html[cursor..after_meta]);
            cursor = after_meta;
            continue;
        }
        let Some(end_rel) = lower[start..].find('>') else {
            break;
        };
        let end = start + end_rel + 1;
        let tag_lower = &lower[start..end];
        if tag_lower.contains("http-equiv") && tag_lower.contains("content-security-policy") {
            out.push_str(&html[cursor..start]);
            cursor = end;
        } else {
            out.push_str(&html[cursor..end]);
            cursor = end;
        }
    }
    out.push_str(&html[cursor..]);
    out
}

/// Find the byte index right after the opening `<head ...>` tag (case-insensitive).
fn find_head_open_tag_end(html: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("<head") {
        let start = search_from + rel;
        let next = start + 5;
        let boundary_ok = lower
            .as_bytes()
            .get(next)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if boundary_ok {
            let end_rel = lower[start..].find('>')?;
            return Some(start + end_rel + 1);
        }
        search_from = next;
    }
    None
}

/// Defence-in-depth client sanitiser for `reader.html` (`sanitizeReaderHtmlClient` in `types.ts`).
/// Strips `<script>`, `<iframe>`, `<style>`, inline `on*=` handlers, `javascript:` hrefs, and
/// non-`data:image/` images.
pub fn sanitize_reader_html_client(html: &str) -> String {
    let mut s = strip_paired_tag(html, "script");
    s = strip_paired_tag(&s, "iframe");
    s = strip_paired_tag(&s, "style");
    s = strip_remote_images(&s);
    s = strip_inline_event_handlers(&s);
    s = neutralize_javascript_hrefs(&s);
    s
}

fn strip_paired_tag(input: &str, tag: &str) -> String {
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}");
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel) = lower[cursor..].find(&open_pat) {
        let start = cursor + rel;
        let after = start + open_pat.len();
        let boundary = lower
            .as_bytes()
            .get(after)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if !boundary {
            out.push_str(&input[cursor..after]);
            cursor = after;
            continue;
        }
        out.push_str(&input[cursor..start]);
        if let Some(close_rel) = lower[after..].find(&close_pat) {
            let close_start = after + close_rel;
            if let Some(gt_rel) = lower[close_start..].find('>') {
                cursor = close_start + gt_rel + 1;
            } else {
                cursor = input.len();
                break;
            }
        } else if let Some(gt_rel) = lower[after..].find('>') {
            cursor = after + gt_rel + 1;
        } else {
            cursor = input.len();
            break;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn strip_remote_images(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel) = lower[cursor..].find("<img") {
        let start = cursor + rel;
        let after = start + 4;
        let boundary = lower
            .as_bytes()
            .get(after)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if !boundary {
            out.push_str(&input[cursor..after]);
            cursor = after;
            continue;
        }
        let Some(gt_rel) = lower[start..].find('>') else {
            break;
        };
        let end = start + gt_rel + 1;
        let tag = &lower[start..end];
        let keep = tag.contains("src=\"data:image/") || tag.contains("src='data:image/");
        out.push_str(&input[cursor..start]);
        if keep {
            out.push_str(&input[start..end]);
        }
        cursor = end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn strip_inline_event_handlers(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_tag = false;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            in_tag = true;
            out.push('<');
            i += 1;
            continue;
        }
        if bytes[i] == b'>' {
            in_tag = false;
            out.push('>');
            i += 1;
            continue;
        }
        if in_tag && bytes[i].is_ascii_whitespace() {
            // Check if followed by `on<letters>=`
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j + 2 < bytes.len()
                && bytes[j].eq_ignore_ascii_case(&b'o')
                && bytes[j + 1].eq_ignore_ascii_case(&b'n')
                && bytes[j + 2].is_ascii_alphabetic()
            {
                let mut k = j + 2;
                while k < bytes.len() && bytes[k].is_ascii_alphabetic() {
                    k += 1;
                }
                let mut eq = k;
                while eq < bytes.len() && bytes[eq].is_ascii_whitespace() {
                    eq += 1;
                }
                if eq < bytes.len() && bytes[eq] == b'=' {
                    let mut val = eq + 1;
                    while val < bytes.len() && bytes[val].is_ascii_whitespace() {
                        val += 1;
                    }
                    if val < bytes.len() && (bytes[val] == b'"' || bytes[val] == b'\'') {
                        let q = bytes[val];
                        val += 1;
                        while val < bytes.len() && bytes[val] != q {
                            val += 1;
                        }
                        if val < bytes.len() {
                            val += 1;
                        }
                    } else {
                        while val < bytes.len()
                            && !bytes[val].is_ascii_whitespace()
                            && bytes[val] != b'>'
                        {
                            val += 1;
                        }
                    }
                    i = val;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn neutralize_javascript_hrefs(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel) = lower[cursor..].find("href") {
        let start = cursor + rel;
        let mut p = start + 4;
        let bytes = lower.as_bytes();
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p < bytes.len() && bytes[p] == b'=' {
            p += 1;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < bytes.len() && (bytes[p] == b'"' || bytes[p] == b'\'') {
                let q = bytes[p];
                let val_start = p + 1;
                if let Some(end_rel) = lower[val_start..].find(q as char) {
                    let val_end = val_start + end_rel;
                    if lower[val_start..val_end].trim_start().starts_with("javascript:") {
                        out.push_str(&input[cursor..start]);
                        out.push_str("href=\"#\"");
                        cursor = val_end + 1;
                        continue;
                    }
                }
            }
        }
        out.push_str(&input[cursor..start + 4]);
        cursor = start + 4;
    }
    out.push_str(&input[cursor..]);
    out
}

/// Convert sanitized `reader_html` into clean Markdown for `rune_kit::Markdown` rendering when
/// `reader_md` is unavailable (preserves headings, paragraphs, links, lists, blockquotes, code).
pub fn reader_html_to_markdown(html: &str) -> String {
    let safe = sanitize_reader_html_client(html);
    let mut out = String::with_capacity(safe.len());
    let mut in_pre = false;
    let mut in_blockquote = false;
    let mut link_href: Option<String> = None;
    let mut link_text = String::new();
    let mut i = 0;
    let bytes = safe.as_bytes();

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(gt_rel) = safe[i..].find('>') else {
                break;
            };
            let tag_raw = &safe[i + 1..i + gt_rel];
            let tag_trim = tag_raw.trim();
            let is_close = tag_trim.starts_with('/');
            let name_src = if is_close { &tag_trim[1..] } else { tag_trim };
            let name = name_src
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();

            match (is_close, name.as_str()) {
                (false, "h1") => push_block_prefix(&mut out, "# "),
                (false, "h2") => push_block_prefix(&mut out, "## "),
                (false, "h3") => push_block_prefix(&mut out, "### "),
                (false, "h4") => push_block_prefix(&mut out, "#### "),
                (false, "h5") => push_block_prefix(&mut out, "##### "),
                (false, "h6") => push_block_prefix(&mut out, "###### "),
                (true, "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "div" | "figure" | "figcaption") => {
                    push_blank_line(&mut out);
                }
                (false, "p") => {
                    if !out.is_empty() && !out.ends_with("\n\n") {
                        push_blank_line(&mut out);
                    }
                    if in_blockquote {
                        out.push_str("> ");
                    }
                }
                (false, "br") => out.push_str("  \n"),
                (false, "hr") => push_block_prefix(&mut out, "---\n\n"),
                (false, "blockquote") => {
                    in_blockquote = true;
                    push_block_prefix(&mut out, "> ");
                }
                (true, "blockquote") => {
                    in_blockquote = false;
                    push_blank_line(&mut out);
                }
                (false, "li") => {
                    if !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str("- ");
                }
                (true, "li") => {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                (true, "ul" | "ol") => push_blank_line(&mut out),
                (false, "pre") => {
                    in_pre = true;
                    push_block_prefix(&mut out, "```\n");
                }
                (true, "pre") => {
                    in_pre = false;
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str("```\n\n");
                }
                (false, "code") if !in_pre => {
                    if link_href.is_some() {
                        link_text.push('`');
                    } else {
                        out.push('`');
                    }
                }
                (true, "code") if !in_pre => {
                    if link_href.is_some() {
                        link_text.push('`');
                    } else {
                        out.push('`');
                    }
                }
                (false, "strong" | "b") => {
                    if link_href.is_some() {
                        link_text.push_str("**");
                    } else {
                        out.push_str("**");
                    }
                }
                (true, "strong" | "b") => {
                    if link_href.is_some() {
                        link_text.push_str("**");
                    } else {
                        out.push_str("**");
                    }
                }
                (false, "em" | "i") => {
                    if link_href.is_some() {
                        link_text.push('*');
                    } else {
                        out.push('*');
                    }
                }
                (true, "em" | "i") => {
                    if link_href.is_some() {
                        link_text.push('*');
                    } else {
                        out.push('*');
                    }
                }
                (false, "a") => {
                    if let Some(href) = extract_attr(tag_raw, "href")
                        && is_http_url(&href)
                    {
                        link_href = Some(href);
                        link_text.clear();
                    }
                }
                (true, "a") => {
                    if let Some(href) = link_href.take() {
                        let label = link_text.trim();
                        if label.is_empty() {
                            out.push_str(&format!("[{href}]({href})"));
                        } else {
                            out.push_str(&format!("[{label}]({href})"));
                        }
                        link_text.clear();
                    }
                }
                _ => {}
            }
            i += gt_rel + 1;
        } else {
            let next_lt = safe[i..].find('<').map(|p| i + p).unwrap_or(safe.len());
            let decoded = unescape_html_entities(&safe[i..next_lt]);
            let text_piece = if in_pre {
                decoded
            } else {
                collapse_ws(&decoded)
            };
            if link_href.is_some() {
                link_text.push_str(&text_piece);
            } else if !text_piece.is_empty() {
                if text_piece == " " && (out.is_empty() || out.ends_with(['\n', ' '])) {
                    // Avoid leading whitespace after newlines.
                } else {
                    out.push_str(&text_piece);
                }
            }
            i = next_lt;
        }
    }

    out.trim().to_owned()
}

fn push_blank_line(out: &mut String) {
    if out.is_empty() {
        return;
    }
    if out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

fn push_block_prefix(out: &mut String, prefix: &str) {
    push_blank_line(out);
    out.push_str(prefix);
}

fn extract_attr(tag_raw: &str, attr_name: &str) -> Option<String> {
    let lower = tag_raw.to_ascii_lowercase();
    let needle = format!("{attr_name}=");
    let pos = lower.find(&needle)?;
    let rest = tag_raw[pos + needle.len()..].trim_start();
    if let Some(after_q) = rest.strip_prefix('"') {
        let end = after_q.find('"')?;
        Some(unescape_html_entities(&after_q[..end]))
    } else if let Some(after_q) = rest.strip_prefix('\'') {
        let end = after_q.find('\'')?;
        Some(unescape_html_entities(&after_q[..end]))
    } else {
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == '>')
            .unwrap_or(rest.len());
        Some(unescape_html_entities(&rest[..end]))
    }
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn unescape_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';')
            && semi <= 10
        {
            let entity = &after[..semi];
            let replacement = match entity {
                "amp" => Some("&".to_owned()),
                "lt" => Some("<".to_owned()),
                "gt" => Some(">".to_owned()),
                "quot" => Some("\"".to_owned()),
                "apos" | "#39" | "#x27" => Some("'".to_owned()),
                "nbsp" => Some(" ".to_owned()),
                "mdash" => Some("—".to_owned()),
                "ndash" => Some("–".to_owned()),
                "hellip" => Some("…".to_owned()),
                "laquo" => Some("«".to_owned()),
                "raquo" => Some("»".to_owned()),
                "lsquo" => Some("‘".to_owned()),
                "rsquo" => Some("’".to_owned()),
                "ldquo" => Some("“".to_owned()),
                "rdquo" => Some("”".to_owned()),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(rep) = replacement {
                out.push_str(&rep);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}
