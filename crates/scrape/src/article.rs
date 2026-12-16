//! Article extraction helpers for `article_read` (design doc 249 §9.6):
//! - sibling pass over main-content Markdown producing links with anchor text and sentence context
//! - image extraction with alt text and `<figcaption>` captions
//! - paywall / login / partial / not-article status classification

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use web::excerpt::prose_chars;
use web::fetch::issue::IssueKind;

use crate::Page;

/// Maximum links returned by `article_read` (249 §9.6).
pub const MAX_ARTICLE_LINKS: usize = 200;
/// Maximum images returned by `article_read` (249 §9.6).
pub const MAX_ARTICLE_IMAGES: usize = 30;
/// Maximum sentence context characters per link (249 §9.6).
pub const MAX_LINK_CONTEXT_CHARS: usize = 160;

/// Status of an `article_read` result (249 §9.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArticleStatus {
    /// Main article content extracted cleanly.
    Ok,
    /// Extracted text is shorter than 600 chars while the feed summary is longer, with no paywall signal.
    Partial,
    /// Paywall detected (JSON-LD `isAccessibleForFree: false` or known paywall container).
    Paywalled,
    /// Login wall detected.
    Login,
    /// Bot challenge, WAF block, or SSRF/egress policy block.
    Blocked,
    /// HTTP 404.
    NotFound,
    /// HTTP 410.
    Gone,
    /// Request timed out.
    Timeout,
    /// Listing or home page with no main article content.
    NotArticle,
    /// Response exceeded size cap.
    TooLarge,
    /// Other fetch or extraction failure.
    Error,
}

impl ArticleStatus {
    /// Canonical wire string.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Paywalled => "paywalled",
            Self::Login => "login",
            Self::Blocked => "blocked",
            Self::NotFound => "not_found",
            Self::Gone => "gone",
            Self::Timeout => "timeout",
            Self::NotArticle => "not_article",
            Self::TooLarge => "too_large",
            Self::Error => "error",
        }
    }
}

/// One outbound link found inside an article's main content (249 §9.6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArticleLink {
    /// 1-based index in document order.
    pub n: usize,
    /// Visible anchor text.
    pub text: String,
    /// Resolved absolute `http(s)` URL.
    pub url: String,
    /// Sentence surrounding the link, ≤ 160 chars.
    pub context: String,
}

/// One image found inside an article's main content (249 §9.6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArticleImage {
    /// Resolved absolute `http(s)` URL.
    pub url: String,
    /// Image `alt` text.
    pub alt: String,
    /// Optional `<figcaption>` caption when available.
    pub caption: Option<String>,
}

/// Same-site path prefixes that represent site navigation/chrome rather than article references.
const NAV_PATH_SEGMENTS: &[&str] = &[
    "tag",
    "tags",
    "category",
    "categories",
    "topic",
    "topics",
    "author",
    "authors",
    "about",
    "contact",
    "privacy",
    "privacy-policy",
    "terms",
    "terms-of-service",
    "login",
    "signin",
    "sign-in",
    "signup",
    "sign-up",
    "register",
    "subscribe",
    "subscription",
    "newsletter",
    "search",
    "advertise",
    "careers",
    "help",
    "faq",
    "rss",
    "feed",
    "share",
    "comments",
];

fn is_same_site_nav(resolved: &Url, base: &Url) -> bool {
    let same_host = resolved
        .host_str()
        .zip(base.host_str())
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
    if !same_host {
        return false;
    }
    let path = resolved.path().trim_matches('/');
    if path.is_empty() && resolved.query().is_none() {
        return true;
    }
    if resolved.path() == base.path() && resolved.query() == base.query() {
        return true;
    }
    let first = path
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    NAV_PATH_SEGMENTS.contains(&first.as_str())
}

fn clean_inline_markdown(s: &str) -> String {
    // Strip markdown links `[text](url)` → `text`, images `![alt](url)` → ``,
    // and inline formatting markers (`*`, `_`, `` ` ``) for clean sentence context.
    static IMG_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!\[[^\]]*\]\([^)]*\)").expect("img re"));
    static LINK_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\([^)]*\)").expect("link re"));
    let no_img = IMG_RE.replace_all(s, "");
    let plain = LINK_RE.replace_all(&no_img, "$1");
    let stripped: String = plain
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '`'))
        .collect();
    web::fetch::collapse_ws(&stripped).trim().to_owned()
}

fn sentence_context(line: &str, match_start: usize, match_end: usize) -> String {
    // Find sentence boundaries around `[match_start, match_end]` within the paragraph/line.
    let bytes = line.as_bytes();
    let mut start = 0usize;
    let mut i = match_start;
    while i > 0 {
        i -= 1;
        if matches!(bytes[i], b'.' | b'!' | b'?') && i + 1 < bytes.len() && bytes[i + 1] == b' ' {
            start = i + 2;
            break;
        }
    }
    let mut end = line.len();
    let mut j = match_end;
    while j < bytes.len() {
        if matches!(bytes[j], b'.' | b'!' | b'?')
            && (j + 1 == bytes.len() || bytes[j + 1].is_ascii_whitespace())
        {
            end = j + 1;
            break;
        }
        j += 1;
    }
    let slice = line.get(start..end).unwrap_or(line);
    let cleaned = clean_inline_markdown(slice);
    truncate_chars(&cleaned, MAX_LINK_CONTEXT_CHARS)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].trim_end().to_owned(),
        None => s.to_owned(),
    }
}

/// Extract outbound links with anchor text and surrounding sentence context from
/// main-content Markdown (249 §9.6).
#[must_use]
pub fn extract_article_links(md: &str, base_url: &Url) -> Vec<ArticleLink> {
    let mut out = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut in_fence = false;

    for line in md.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'[' && (i == 0 || bytes[i - 1] != b'!') {
                // Find matching `]` allowing nested brackets.
                let mut depth = 1usize;
                let mut j = i + 1;
                while j < bytes.len() && depth > 0 {
                    match bytes[j] {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                if depth == 0 && j < bytes.len() && bytes[j] == b'(' {
                    let close_bracket = j - 1;
                    let href_start = j + 1;
                    // Find matching `)` allowing balanced parens inside URLs.
                    let mut pdepth = 1usize;
                    let mut k = href_start;
                    while k < bytes.len() && pdepth > 0 {
                        match bytes[k] {
                            b'(' => pdepth += 1,
                            b')' => pdepth -= 1,
                            _ => {}
                        }
                        k += 1;
                    }
                    if pdepth == 0 {
                        let href_end = k - 1;
                        let anchor_raw = &line[i + 1..close_bracket];
                        let dest_raw = line[href_start..href_end].trim();
                        // Strip optional markdown title `"..."` after URL.
                        let href_part = dest_raw
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .trim_matches(|c| c == '<' || c == '>');
                        if !href_part.is_empty()
                            && !href_part.starts_with('#')
                            && !href_part.to_ascii_lowercase().starts_with("mailto:")
                            && !href_part.to_ascii_lowercase().starts_with("javascript:")
                            && let Ok(resolved) = base_url.join(href_part)
                            && matches!(resolved.scheme(), "http" | "https")
                            && !is_same_site_nav(&resolved, base_url)
                        {
                            let mut clean_url = resolved.clone();
                            clean_url.set_fragment(None);
                            let url_str = clean_url.to_string();
                            let dedupe_key = web::url::canonical_key(&url_str);
                            let anchor = clean_inline_markdown(anchor_raw);
                            if !anchor.is_empty() && seen_keys.insert(dedupe_key) {
                                let context = sentence_context(line, i, k);
                                out.push(ArticleLink {
                                    n: out.len() + 1,
                                    text: truncate_chars(&anchor, 200),
                                    url: url_str,
                                    context,
                                });
                                if out.len() >= MAX_ARTICLE_LINKS {
                                    return out;
                                }
                            }
                        }
                        i = k;
                        continue;
                    }
                }
            }
            i += 1;
        }
    }
    out
}

static FIGURE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<figure\b[^>]*>(.*?)</figure>").expect("figure re"));
static FIGCAPTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<figcaption\b[^>]*>(.*?)</figcaption>").expect("figcaption re")
});
static IMG_SRC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<img\b[^>]*\bsrc\s*=\s*(?:"([^"]+)"|'([^']+)'|([^\s"'=<>`]+))"#)
        .expect("img src re")
});

fn extract_figcaptions(html: &str, base_url: &Url) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if html.is_empty() {
        return map;
    }
    for cap in FIGURE_RE.captures_iter(html) {
        let inner = &cap[1];
        let Some(fc) = FIGCAPTION_RE.captures(inner) else {
            continue;
        };
        let caption = web::feed::clean_html_text(&fc[1], 300);
        if caption.is_empty() {
            continue;
        }
        if let Some(img) = IMG_SRC_RE.captures(inner) {
            let src = img
                .get(1)
                .or_else(|| img.get(2))
                .or_else(|| img.get(3))
                .map(|m| html_escape::decode_html_entities(m.as_str()).into_owned())
                .unwrap_or_default();
            if let Ok(resolved) = base_url.join(src.trim())
                && matches!(resolved.scheme(), "http" | "https")
            {
                map.entry(resolved.to_string()).or_insert(caption);
            }
        }
    }
    map
}

/// Extract `http(s)` images from main-content Markdown, enriching with `<figcaption>`
/// captions from the HTML when present (≤ 30 images, 249 §9.6).
#[must_use]
pub fn extract_article_images(md: &str, html: &str, base_url: &Url) -> Vec<ArticleImage> {
    let captions = extract_figcaptions(html, base_url);
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut in_fence = false;

    for line in md.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        while i + 1 < bytes.len() {
            if bytes[i] == b'!' && bytes[i + 1] == b'[' {
                let mut depth = 1usize;
                let mut j = i + 2;
                while j < bytes.len() && depth > 0 {
                    match bytes[j] {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                if depth == 0 && j < bytes.len() && bytes[j] == b'(' {
                    let close_bracket = j - 1;
                    let src_start = j + 1;
                    if let Some(rel) = line[src_start..].find(')') {
                        let dest_raw = line[src_start..src_start + rel].trim();
                        let src_part = dest_raw
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .trim_matches(|c| c == '<' || c == '>');
                        if let Ok(resolved) = base_url.join(src_part)
                            && matches!(resolved.scheme(), "http" | "https")
                        {
                            let url_str = resolved.to_string();
                            if seen.insert(url_str.clone()) {
                                let alt = clean_inline_markdown(&line[i + 2..close_bracket]);
                                let caption = captions.get(&url_str).cloned();
                                out.push(ArticleImage {
                                    url: url_str,
                                    alt: truncate_chars(&alt, 300),
                                    caption,
                                });
                                if out.len() >= MAX_ARTICLE_IMAGES {
                                    return out;
                                }
                            }
                        }
                        i = src_start + rel + 1;
                        continue;
                    }
                }
            }
            i += 1;
        }
    }
    out
}

static JSON_LD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<script\b[^>]*type\s*=\s*["']application/ld\+json["'][^>]*>(.*?)</script>"#)
        .expect("json-ld re")
});

static PAYWALL_ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:class|id)\s*=\s*["'][^"']*\b(?:paywall|metered-content|subscriber-only|piano-offer|tp-modal|regwall|pw-container|article-paywall)\b[^"']*["']|data-paywall\s*=\s*["']?(?:true|1|yes)"#,
    )
    .expect("paywall attr re")
});

fn json_ld_is_paywalled(val: &Value) -> bool {
    match val {
        Value::Object(map) => {
            if let Some(v) = map.get("isAccessibleForFree") {
                match v {
                    Value::Bool(false) => return true,
                    Value::String(s) if s.eq_ignore_ascii_case("false") => return true,
                    _ => {}
                }
            }
            map.values().any(json_ld_is_paywalled)
        }
        Value::Array(items) => items.iter().any(json_ld_is_paywalled),
        _ => false,
    }
}

/// Detect paywall signals in raw HTML (JSON-LD `isAccessibleForFree: false` or known
/// paywall containers; 249 §9.6).
#[must_use]
pub fn detect_paywall(html: &str) -> Option<String> {
    if html.is_empty() {
        return None;
    }
    for cap in JSON_LD_RE.captures_iter(html) {
        let body = cap[1].trim();
        if let Ok(val) = serde_json::from_str::<Value>(body)
            && json_ld_is_paywalled(&val)
        {
            return Some("paywall: isAccessibleForFree=false".to_owned());
        }
    }
    if PAYWALL_ATTR_RE.is_match(html) {
        return Some("paywall: paywall container detected".to_owned());
    }
    None
}

/// Classify a fetched [`Page`] into `(ArticleStatus, Option<issue>)` (249 §9.6).
#[must_use]
pub fn classify_article(page: &Page, feed_summary_len: Option<usize>) -> (ArticleStatus, Option<String>) {
    if let Some(pw) = detect_paywall(&page.html) {
        return (ArticleStatus::Paywalled, Some(pw));
    }
    if let Some(issue) = &page.issue {
        match issue.kind {
            IssueKind::LoginRequired => {
                return (
                    ArticleStatus::Login,
                    Some(format!("login wall: {}", issue.detail)),
                );
            }
            IssueKind::AccessChallenge | IssueKind::RateLimited => {
                return (
                    ArticleStatus::Blocked,
                    Some(format!("blocked: {}", issue.detail)),
                );
            }
            IssueKind::ConsentWall if prose_chars(&page.markdown) < 200 => {
                return (
                    ArticleStatus::Blocked,
                    Some(format!("consent wall: {}", issue.detail)),
                );
            }
            IssueKind::EmptyShell if prose_chars(&page.markdown) < 120 => {
                return (
                    ArticleStatus::NotArticle,
                    Some(format!("no main content: {}", issue.detail)),
                );
            }
            _ => {}
        }
    }
    let prose = prose_chars(&page.markdown);
    if let Some(sum_len) = feed_summary_len
        && prose < 600
        && sum_len > prose
    {
        return (
            ArticleStatus::Partial,
            Some("extracted text shorter than feed summary".to_owned()),
        );
    }
    if prose < 120 {
        return (
            ArticleStatus::NotArticle,
            Some("no main article content found".to_owned()),
        );
    }
    (ArticleStatus::Ok, None)
}

/// Map a scrape/fetch error string into `(ArticleStatus, issue)` without raising (249 §9.6).
#[must_use]
pub fn classify_scrape_error(err: &str) -> (ArticleStatus, String) {
    let lower = err.to_ascii_lowercase();
    if lower.contains("http 404") {
        (ArticleStatus::NotFound, "HTTP 404".to_owned())
    } else if lower.contains("http 410") {
        (ArticleStatus::Gone, "HTTP 410".to_owned())
    } else if lower.contains("http 401") || lower.contains("http 403") {
        (ArticleStatus::Blocked, err.to_owned())
    } else if lower.contains("timed out") || lower.contains("timeout") {
        (ArticleStatus::Timeout, "request timed out".to_owned())
    } else if lower.contains("too large") {
        (ArticleStatus::TooLarge, err.to_owned())
    } else if lower.contains("rejected:") || lower.contains("blocked") {
        (ArticleStatus::Blocked, err.to_owned())
    } else {
        (ArticleStatus::Error, err.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_links_with_anchor_text_context_and_filters_nav() {
        let base = Url::parse("https://orbitweekly.example/2026/12/petrel").unwrap();
        let md = "\
Halcyon Launch published its [flight data summary](https://halcyon.example/flights/7?utm_source=x#top) on Tuesday. \
The regulator posted a [licence notice](/notices/2026-1184) alongside [earlier coverage](https://halcyon.example/flights/7).
Skip [Home](/) and [About](/about) and [Email](mailto:hi@example.com) and [JS](javascript:void(0)) and ![diagram](/img/stage.png).";

        let links = extract_article_links(md, &base);
        assert_eq!(links.len(), 2, "links: {links:#?}");
        assert_eq!(links[0].n, 1);
        assert_eq!(links[0].text, "flight data summary");
        assert_eq!(
            links[0].url,
            "https://halcyon.example/flights/7?utm_source=x"
        );
        assert!(links[0].context.contains("flight data summary"));
        assert!(links[0].context.len() <= MAX_LINK_CONTEXT_CHARS);

        assert_eq!(links[1].n, 2);
        assert_eq!(links[1].text, "licence notice");
        assert_eq!(
            links[1].url,
            "https://orbitweekly.example/notices/2026-1184"
        );
    }

    #[test]
    fn extracts_images_with_alt_and_figcaption() {
        let base = Url::parse("https://orbitweekly.example/2026/12/petrel").unwrap();
        let md = "![Petrel on pad](/img/pad.jpg)\n![data](data:image/png;base64,AAA)";
        let html = r#"<figure><img src="/img/pad.jpg" alt="Petrel on pad"><figcaption>Petrel after touchdown.</figcaption></figure>"#;
        let imgs = extract_article_images(md, html, &base);
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0].url, "https://orbitweekly.example/img/pad.jpg");
        assert_eq!(imgs[0].alt, "Petrel on pad");
        assert_eq!(
            imgs[0].caption.as_deref(),
            Some("Petrel after touchdown.")
        );
    }

    #[test]
    fn detects_json_ld_paywall_and_containers() {
        let html = r#"<html><head><script type="application/ld+json">{"@type":"NewsArticle","isAccessibleForFree":false}</script></head><body>Teaser</body></html>"#;
        assert_eq!(
            detect_paywall(html).as_deref(),
            Some("paywall: isAccessibleForFree=false")
        );

        let html2 = r#"<html><body><div class="article-paywall">Subscribe now</div></body></html>"#;
        assert!(detect_paywall(html2).is_some());

        let open_html = r#"<html><head><script type="application/ld+json">{"@type":"NewsArticle","isAccessibleForFree":true}</script></head><body>Full article</body></html>"#;
        assert!(detect_paywall(open_html).is_none());
    }
}
