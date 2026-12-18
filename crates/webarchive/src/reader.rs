//! Reader extraction, image downscaling, thumbnailing and tile screenshot stitching (design doc 252 §4.3, §5.1).

use std::cell::RefCell;
use std::collections::HashMap;
#[cfg(test)]
use std::io::Cursor;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use dom_smoothie::{Config as SmoothieConfig, Readability};
use html_to_markdown_rs::{
    ConversionOptions, PreprocessingOptions, PreprocessingPreset, TierStrategy, convert,
};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageFormat, RgbaImage};
use lol_html::{RewriteStrSettings, element, rewrite_str};
use pulldown_cmark::{Options as MdOptions, Parser as MdParser, html as md_html};
use url::Url;
use web::fetch::Fetcher as WebFetcher;

use crate::budgets::{
    MAX_ASSET_BYTES, MAX_READER_HTML_BYTES, MAX_READER_MD_BYTES, MAX_SHOT_BYTES, MAX_SHOT_HEIGHT,
    MAX_THUMB_BYTES, READER_IMG_MAX_SIDE, READER_PNG_KEEP_CAP, SHOT_WIDTH, THUMB_HEIGHT,
    THUMB_WIDTH,
};
use crate::fetcher::{AssetCookiePolicy, decode_bounded};
use crate::sanitize::sanitize_reader_html;

/// Elements excluded from markdown conversion (matches `web::fetch::text::EXCLUDE`).
const MD_EXCLUDE: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "iframe", "canvas", "object", "embed",
    "form", "nav", "footer", "aside",
];

/// Extracted reader artifacts and article metadata.
#[derive(Clone, Debug, Default)]
pub struct ReaderExtraction {
    /// Clean markdown (`reader.md`), matching `read_url` / `select_main` output.
    pub markdown: String,
    /// Sanitised reader HTML (`reader.html`) with downscaled images inlined as `data:` URIs.
    pub html: String,
    /// Article title.
    pub title: Option<String>,
    /// Author / byline.
    pub byline: Option<String>,
    /// Site name.
    pub site_name: Option<String>,
    /// Excerpt (≤ 400 chars).
    pub excerpt: Option<String>,
    /// Published timestamp if detected.
    pub published: Option<String>,
    /// Modified timestamp if detected.
    pub modified: Option<String>,
    /// BCP 47 language code.
    pub lang: Option<String>,
    /// Lead image URL (`og:image` or first article image).
    pub lead_image_url: Option<String>,
    /// Raw bytes of the first fetched lead/article image (for thumbnail fallback).
    pub lead_image_bytes: Option<Vec<u8>>,
    /// Word count of `markdown`.
    pub words: u32,
    /// Reading time in minutes (at 230 wpm, min 1 when `words > 0`).
    pub reading_min: u32,
    /// Count of images omitted due to reader HTML size cap or fetch failure.
    pub skipped_images: u32,
}

/// Promote common lazy-load image attributes (`data-src`, `data-original`, `data-lazy-src`) into
/// `src` when `src` is missing or a tiny placeholder (252 §5.3).
#[must_use]
pub fn promote_lazy_images(html: &str) -> String {
    rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![element!("img", |el| {
                let current_src = el.get_attribute("src").unwrap_or_default();
                let is_placeholder = current_src.trim().is_empty()
                    || current_src.starts_with("data:image/gif")
                    || current_src.starts_with("data:image/svg+xml")
                    || current_src.contains("placeholder")
                    || current_src.contains("blank.");
                if is_placeholder {
                    for attr in ["data-src", "data-lazy-src", "data-original", "data-url"] {
                        if let Some(real) = el.get_attribute(attr) {
                            let trimmed = real.trim();
                            if !trimmed.is_empty() && !trimmed.starts_with("data:") {
                                let _ = el.set_attribute("src", trimmed);
                                break;
                            }
                        }
                    }
                }
                if el.get_attribute("loading").is_some() {
                    el.remove_attribute("loading");
                }
                Ok(())
            })],
            ..RewriteStrSettings::new()
        },
    )
    .unwrap_or_else(|_| html.to_owned())
}

/// Strip JSON data islands before reader extraction on credentialed captures (252 §10.2).
fn strip_json_islands(html: &str) -> String {
    rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![element!(
                "script[type='application/json'], script[type=\"application/json\"], #__NEXT_DATA__, #__NUXT__",
                |el| {
                    el.remove();
                    Ok(())
                }
            )],
            ..RewriteStrSettings::new()
        },
    )
    .unwrap_or_else(|_| html.to_owned())
}

/// Convert `html` to main-content markdown using the exact `select_main` + `html-to-markdown-rs`
/// pipeline used by `read_url` / `scrape_url` (252 §4.3).
#[must_use]
pub fn html_to_reader_markdown(html: &str, url: &str) -> String {
    let selected =
        firecrawl_native::select_main(html, url, &firecrawl_native::SelectOptions::default()).html;

    let options = ConversionOptions {
        extract_metadata: false,
        skip_images: true,
        exclude_selectors: MD_EXCLUDE.iter().map(|s| (*s).to_owned()).collect(),
        preprocessing: PreprocessingOptions {
            preset: PreprocessingPreset::Aggressive,
            ..PreprocessingOptions::default()
        },
        tier_strategy: TierStrategy::Tier2,
        ..ConversionOptions::default()
    };
    let raw_md = convert(&selected, options)
        .ok()
        .and_then(|r| r.content)
        .unwrap_or_default();
    let mut md = firecrawl_native::post_process_markdown(raw_md);
    if md.len() > MAX_READER_MD_BYTES {
        let mut end = MAX_READER_MD_BYTES;
        while end > 0 && !md.is_char_boundary(end) {
            end -= 1;
        }
        md.truncate(end);
    }
    md
}

/// Render markdown to plain HTML (used as the Reader fallback when `dom_smoothie` extracts
/// fewer than 30% of `select_main`'s words, 252 §4.3).
#[must_use]
pub fn markdown_to_html(md: &str) -> String {
    let mut opts = MdOptions::empty();
    opts.insert(MdOptions::ENABLE_TABLES);
    opts.insert(MdOptions::ENABLE_STRIKETHROUGH);
    let parser = MdParser::new_ext(md, opts);
    let mut out = String::new();
    md_html::push_html(&mut out, parser);
    out
}

/// Count words in `text`.
#[must_use]
pub fn word_count(text: &str) -> u32 {
    u32::try_from(text.split_whitespace().count()).unwrap_or(u32::MAX)
}

/// Compute reading time in minutes at ~230 words/min (min 1 for non-empty text).
#[must_use]
pub fn reading_minutes(words: u32) -> u32 {
    if words == 0 {
        0
    } else {
        words.div_ceil(230).max(1)
    }
}

/// Extract an excerpt of at most 400 characters from `text`.
#[must_use]
pub fn make_excerpt(text: &str, max_chars: usize) -> Option<String> {
    let compact: String = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = compact.trim();
    if trimmed.is_empty() {
        return None;
    }
    let count = trimmed.chars().count();
    if count <= max_chars {
        Some(trimmed.to_owned())
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        Some(s)
    }
}

/// Extract `og:image` or `twitter:image` URL from `<meta>` tags.
fn extract_meta_image(html: &str, base_url: &str) -> Option<String> {
    let found = Rc::new(RefCell::new(Option::<String>::None));
    let slot = found.clone();
    let _ = rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![element!("meta[content]", move |el| {
                if slot.borrow().is_some() {
                    return Ok(());
                }
                let prop = el
                    .get_attribute("property")
                    .or_else(|| el.get_attribute("name"))
                    .unwrap_or_default();
                if (prop.eq_ignore_ascii_case("og:image")
                    || prop.eq_ignore_ascii_case("twitter:image"))
                    && let Some(content) = el.get_attribute("content")
                {
                    let c = content.trim();
                    if !c.is_empty() {
                        *slot.borrow_mut() = Some(c.to_owned());
                    }
                }
                Ok(())
            })],
            ..RewriteStrSettings::new()
        },
    );
    let raw = found.borrow().clone()?;
    resolve_http_url(&raw, base_url)
}

fn resolve_http_url(raw: &str, base_url: &str) -> Option<String> {
    let u = Url::parse(raw)
        .ok()
        .or_else(|| Url::parse(base_url).ok().and_then(|b| b.join(raw).ok()))?;
    matches!(u.scheme(), "http" | "https").then(|| u.to_string())
}

/// Downscale an image to at most `READER_IMG_MAX_SIDE` px on the long side and encode as
/// JPEG q80 (or keep original PNG if PNG and `< 200 KB`), returning a `data:` URI (252 §5.1).
pub fn downscale_reader_image(bytes: &[u8]) -> Option<(String, usize)> {
    let fmt = image::guess_format(bytes).ok();
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }

    // Keep small PNGs (line art / diagrams) as PNG when already within dimension & 200 KB cap.
    if fmt == Some(ImageFormat::Png)
        && bytes.len() <= READER_PNG_KEEP_CAP
        && w.max(h) <= READER_IMG_MAX_SIDE
    {
        let uri = format!("data:image/png;base64,{}", BASE64.encode(bytes));
        let len = uri.len();
        return Some((uri, len));
    }

    let resized = if w.max(h) > READER_IMG_MAX_SIDE {
        img.resize(
            READER_IMG_MAX_SIDE,
            READER_IMG_MAX_SIDE,
            FilterType::Triangle,
        )
    } else {
        img
    };
    let rgb = resized.to_rgb8();
    let mut out = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut out, 80);
    enc.encode_image(&rgb).ok()?;
    let uri = format!("data:image/jpeg;base64,{}", BASE64.encode(&out));
    let len = uri.len();
    Some((uri, len))
}

/// Produce a 640×400 JPEG q70 thumbnail (≤ 80 KB) by cropping from the top of `bytes` (252 §5.1).
#[must_use]
pub fn encode_thumbnail(bytes: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    // Scale so width >= THUMB_WIDTH and height >= THUMB_HEIGHT, then crop top-center 640x400.
    let scale_w = f64::from(THUMB_WIDTH) / f64::from(w);
    let scale_h = f64::from(THUMB_HEIGHT) / f64::from(h);
    let scale = scale_w.max(scale_h);
    let new_w = ((f64::from(w) * scale).ceil() as u32).max(THUMB_WIDTH);
    let new_h = ((f64::from(h) * scale).ceil() as u32).max(THUMB_HEIGHT);
    let resized = img.resize_exact(new_w, new_h, FilterType::Triangle);
    let crop_x = (new_w.saturating_sub(THUMB_WIDTH)) / 2;
    let cropped = resized.crop_imm(crop_x, 0, THUMB_WIDTH, THUMB_HEIGHT);
    let rgb = cropped.to_rgb8();

    for quality in [70u8, 55, 40, 28] {
        let mut out = Vec::new();
        let mut enc = JpegEncoder::new_with_quality(&mut out, quality);
        if enc.encode_image(&rgb).is_ok() && out.len() <= MAX_THUMB_BYTES {
            return Some(out);
        }
    }
    None
}

/// Stitch one or more tile viewport screenshot images vertically into a single full-page JPEG
/// (`shot.jpg`, width ≤ 1280, height ≤ 16 384, JPEG q75 ≤ 4 MB) (252 §5.1, §13 P1).
///
/// Returns `(jpeg_bytes, width, height, truncated)`.
#[must_use]
pub fn stitch_tile_screenshots(frames: &[Vec<u8>]) -> Option<(Vec<u8>, u32, u32, bool)> {
    let mut decoded: Vec<DynamicImage> = Vec::new();
    for raw in frames {
        if let Ok(img) = image::load_from_memory(raw)
            && img.width() > 0
            && img.height() > 0
        {
            decoded.push(img);
        }
    }
    if decoded.is_empty() {
        return None;
    }

    // Normalise all frames to the first frame's width (capped at SHOT_WIDTH).
    let target_w = decoded[0].width().clamp(1, SHOT_WIDTH);
    let mut scaled: Vec<RgbaImage> = Vec::with_capacity(decoded.len());
    let mut total_h: u64 = 0;
    let mut truncated = false;

    for img in decoded {
        let img = if img.width() != target_w {
            let new_h = ((u64::from(img.height()) * u64::from(target_w)) / u64::from(img.width()))
                .max(1) as u32;
            img.resize_exact(target_w, new_h, FilterType::Triangle)
        } else {
            img
        };
        let remaining = u64::from(MAX_SHOT_HEIGHT).saturating_sub(total_h);
        if remaining == 0 {
            truncated = true;
            break;
        }
        let h = u64::from(img.height());
        if h > remaining {
            let cropped = img.crop_imm(0, 0, target_w, remaining as u32).to_rgba8();
            total_h = total_h.saturating_add(remaining);
            scaled.push(cropped);
            truncated = true;
            break;
        }
        total_h = total_h.saturating_add(h);
        scaled.push(img.to_rgba8());
    }

    let final_h = u32::try_from(total_h).ok()?.max(1);
    let mut canvas = RgbaImage::new(target_w, final_h);
    let mut y_off = 0u32;
    for frame in &scaled {
        image::imageops::overlay(&mut canvas, frame, 0, i64::from(y_off));
        y_off = y_off.saturating_add(frame.height());
    }

    let rgb = DynamicImage::ImageRgba8(canvas).to_rgb8();
    for quality in [75u8, 60, 45, 30] {
        let mut out = Vec::new();
        let mut enc = JpegEncoder::new_with_quality(&mut out, quality);
        if enc.encode_image(&rgb).is_ok() && out.len() <= MAX_SHOT_BYTES {
            return Some((out, target_w, final_h, truncated));
        }
    }
    None
}

/// Extract `reader.md`, `reader.html` (with inlined downscaled images), and article metadata
/// from `html` (252 §4.3, §5.1).
pub async fn extract_reader(
    raw_html: &str,
    url: &str,
    credentialed: bool,
    fetcher: Option<Arc<WebFetcher>>,
    cookies: &AssetCookiePolicy,
) -> ReaderExtraction {
    let working_html = if credentialed {
        strip_json_islands(&promote_lazy_images(raw_html))
    } else {
        promote_lazy_images(raw_html)
    };

    let markdown = html_to_reader_markdown(&working_html, url);
    let md_words = word_count(&markdown);

    let (
        title,
        byline,
        site_name,
        excerpt,
        published,
        modified,
        lang,
        mut reader_html,
        smoothie_image,
    ) = {
        let smoothie_cfg = SmoothieConfig {
            keep_classes: false,
            ..SmoothieConfig::default()
        };
        let parsed_article = Readability::new(working_html.as_str(), Some(url), Some(smoothie_cfg))
            .ok()
            .and_then(|mut r| r.parse().ok());

        match parsed_article {
            Some(art) => {
                let smoothie_words = word_count(&art.text_content);
                // 252 §4.3: if dom_smoothie yields < 30% of select_main's words, fall back to markdown HTML.
                let html_body =
                    if md_words >= 50 && (smoothie_words as u64) * 10 < (md_words as u64) * 3 {
                        markdown_to_html(&markdown)
                    } else {
                        art.content.to_string()
                    };
                (
                    (!art.title.trim().is_empty()).then(|| art.title.trim().to_owned()),
                    art.byline.filter(|s| !s.trim().is_empty()),
                    art.site_name.filter(|s| !s.trim().is_empty()),
                    art.excerpt.filter(|s| !s.trim().is_empty()),
                    art.published_time.filter(|s| !s.trim().is_empty()),
                    art.modified_time.filter(|s| !s.trim().is_empty()),
                    art.lang.filter(|s| !s.trim().is_empty()),
                    html_body,
                    art.image.filter(|s| !s.trim().is_empty()),
                )
            }
            None => (
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                markdown_to_html(&markdown),
                None,
            ),
        }
    };

    let lead_image_url = smoothie_image
        .as_deref()
        .and_then(|u| resolve_http_url(u, url))
        .or_else(|| extract_meta_image(&working_html, url));

    // Discover remote image URLs inside `reader_html`.
    let img_srcs = collect_img_srcs(&reader_html, url);
    let mut inlined: HashMap<String, String> = HashMap::new();
    let mut lead_image_bytes: Option<Vec<u8>> = None;
    let mut skipped_images: u32 = 0;
    let mut budget_used = reader_html.len();

    if let Some(fetcher) = &fetcher {
        // Fetch lead image first if not already in `img_srcs` (for thumbnail fallback).
        if let Some(lead_url) = &lead_image_url
            && !img_srcs.iter().any(|(_, resolved)| resolved == lead_url)
            && let Some(raw) = fetch_image_bytes(fetcher, lead_url, cookies).await
        {
            lead_image_bytes = Some(raw);
        }

        // Inline article images up to the 6 MB reader HTML budget (252 §5.1).
        for (raw_src, resolved_url) in img_srcs {
            if inlined.contains_key(&raw_src) {
                continue;
            }
            if budget_used >= MAX_READER_HTML_BYTES {
                skipped_images = skipped_images.saturating_add(1);
                continue;
            }
            let Some(img_bytes) = fetch_image_bytes(fetcher, &resolved_url, cookies).await else {
                skipped_images = skipped_images.saturating_add(1);
                continue;
            };
            if lead_image_bytes.is_none() {
                lead_image_bytes = Some(img_bytes.clone());
            }
            let Some((data_uri, uri_len)) = downscale_reader_image(&img_bytes) else {
                skipped_images = skipped_images.saturating_add(1);
                continue;
            };
            if budget_used.saturating_add(uri_len) > MAX_READER_HTML_BYTES {
                skipped_images = skipped_images.saturating_add(1);
                continue;
            }
            budget_used = budget_used.saturating_add(uri_len);
            inlined.insert(raw_src, data_uri);
        }
    }

    // Rewrite `<img src=...>` to inlined data URIs (or captioned placeholder when over budget).
    reader_html = apply_inlined_images(&reader_html, &inlined);
    let sanitized_html =
        sanitize_reader_html(&reader_html, credentialed).unwrap_or_else(|_| String::new());

    let words = word_count(&markdown);
    let final_excerpt = excerpt
        .map(|e| make_excerpt(&e, 400).unwrap_or(e))
        .or_else(|| make_excerpt(&markdown, 400));

    ReaderExtraction {
        markdown,
        html: sanitized_html,
        title,
        byline,
        site_name,
        excerpt: final_excerpt,
        published,
        modified,
        lang,
        lead_image_url,
        lead_image_bytes,
        words,
        reading_min: reading_minutes(words),
        skipped_images,
    }
}

fn collect_img_srcs(html: &str, base_url: &str) -> Vec<(String, String)> {
    let found = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    let slot = found.clone();
    let base = base_url.to_owned();
    let _ = rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![element!("img[src]", move |el| {
                if let Some(src) = el.get_attribute("src") {
                    let trimmed = src.trim();
                    if !trimmed.is_empty()
                        && !trimmed.starts_with("data:")
                        && let Some(resolved) = resolve_http_url(trimmed, &base)
                    {
                        slot.borrow_mut().push((src, resolved));
                    }
                }
                Ok(())
            })],
            ..RewriteStrSettings::new()
        },
    );
    found.borrow().clone()
}

fn apply_inlined_images(html: &str, inlined: &HashMap<String, String>) -> String {
    let map = inlined.clone();
    rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![element!("img[src]", move |el| {
                let Some(src) = el.get_attribute("src") else {
                    return Ok(());
                };
                if src
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("data:image/")
                {
                    return Ok(());
                }
                if let Some(data_uri) = map.get(&src) {
                    let _ = el.set_attribute("src", data_uri);
                } else {
                    let alt = el
                        .get_attribute("alt")
                        .map(|a| a.trim().to_owned())
                        .filter(|a| !a.is_empty());
                    let caption = match alt {
                        Some(a) => format!("Image omitted: {a}"),
                        None => "Image omitted (offline budget)".to_owned(),
                    };
                    let escaped = caption
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;");
                    el.replace(
                        &format!("<figure><figcaption>{escaped}</figcaption></figure>"),
                        lol_html::html_content::ContentType::Html,
                    );
                }
                Ok(())
            })],
            ..RewriteStrSettings::new()
        },
    )
    .unwrap_or_else(|_| html.to_owned())
}

async fn fetch_image_bytes(
    fetcher: &WebFetcher,
    url: &str,
    cookies: &AssetCookiePolicy,
) -> Option<Vec<u8>> {
    let parsed = Url::parse(url).ok()?;
    let mut headers = Vec::new();
    if let Some(cookie) = cookies.cookie_for(&parsed) {
        headers.push(("cookie".to_owned(), cookie.to_owned()));
    }
    let cap = usize::try_from(MAX_ASSET_BYTES).unwrap_or(8 * 1024 * 1024);
    let resp = fetcher
        .request_asset("GET", url, &headers, cap, Some(Duration::from_secs(10)))
        .await
        .ok()?;
    if resp.too_large || !(200..300).contains(&resp.status) {
        return None;
    }
    let encoding = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, v)| v.as_str());
    decode_bounded(resp.body, encoding, cap).ok()
}

/// Extract text from a PDF byte buffer via `anydoc` for PDF-URL archives (252 §5.1).
#[must_use]
pub fn extract_pdf_markdown(pdf_bytes: &[u8]) -> Option<String> {
    let mut md = anydoc::to_markdown_bytes(pdf_bytes, Some(anydoc::Format::Pdf)).ok()?;
    if md.trim().is_empty() {
        return None;
    }
    if md.len() > MAX_READER_MD_BYTES {
        let mut end = MAX_READER_MD_BYTES;
        while end > 0 && !md.is_char_boundary(end) {
            end -= 1;
        }
        md.truncate(end);
    }
    Some(md)
}

/// Create a tiny valid PNG image in memory (for unit tests).
#[cfg(test)]
pub(crate) fn test_png(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_pixel(w, h, image::Rgba(color));
    let mut buf = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promote_lazy_images_resolves_data_src_and_drops_loading() {
        let html = r#"<img loading="lazy" src="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7" data-src="/hero.jpg" alt="Hero">"#;
        let out = promote_lazy_images(html);
        assert!(out.contains("src=\"/hero.jpg\""), "got: {out}");
        assert!(!out.contains("loading=\"lazy\""), "got: {out}");
    }

    #[test]
    fn thumbnail_encodes_640x400_under_80kb() {
        let png = test_png(1280, 2000, [40, 120, 200, 255]);
        let thumb = encode_thumbnail(&png).expect("thumbnail");
        assert!(thumb.len() <= MAX_THUMB_BYTES);
        let decoded = image::load_from_memory(&thumb).unwrap();
        assert_eq!(decoded.dimensions(), (THUMB_WIDTH, THUMB_HEIGHT));
    }

    #[test]
    fn stitch_tile_screenshots_combines_and_caps_height() {
        let a = test_png(800, 500, [255, 0, 0, 255]);
        let b = test_png(800, 500, [0, 255, 0, 255]);
        let (jpg, w, h, truncated) = stitch_tile_screenshots(&[a, b]).expect("stitched");
        assert_eq!(w, 800);
        assert_eq!(h, 1000);
        assert!(!truncated);
        assert!(jpg.len() <= MAX_SHOT_BYTES);
    }

    #[test]
    fn downscale_reader_image_keeps_small_png_and_shrinks_large() {
        let small = test_png(200, 100, [10, 20, 30, 255]);
        let (uri, _) = downscale_reader_image(&small).unwrap();
        assert!(uri.starts_with("data:image/png;base64,"));

        let huge = test_png(2400, 1200, [10, 20, 30, 255]);
        let (uri2, _) = downscale_reader_image(&huge).unwrap();
        assert!(uri2.starts_with("data:image/jpeg;base64,"));
        let raw = BASE64
            .decode(uri2.strip_prefix("data:image/jpeg;base64,").unwrap())
            .unwrap();
        let decoded = image::load_from_memory(&raw).unwrap();
        assert!(decoded.width() <= READER_IMG_MAX_SIDE);
        assert!(decoded.height() <= READER_IMG_MAX_SIDE);
    }
}
