//! Streaming `lol_html` sanitiser passes for archived HTML (design doc 252 §10.1–§10.2).
//!
//! Two distinct passes:
//! 1. [`sanitize_page_html`] — for `page.html`: removes scripts, `on*` handlers, `javascript:`
//!    URLs, `<meta http-equiv="refresh">`, `<base>`, `<object>`/`<embed>`, hidden inputs, input
//!    `value` attributes, `<textarea>` contents, rewrites `<form action>` to `#`, drops JSON
//!    islands (`__NEXT_DATA__`, `__NUXT__`), strips large `data-*` attributes (> 1 KB) and
//!    token-like query params on credentialed captures, and injects [`STRICT_CSP`].
//! 2. [`sanitize_reader_html`] — allowlist sanitiser for `reader.html` rendered inside the
//!    app's own DOM (headings, paragraphs, lists, tables, figures, `img[src^=data:]`,
//!    `a[href^=http]`, code, quotes; no `style`, no `class`, no scripts).

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use lol_html::html_content::ContentType;
use lol_html::{RewriteStrSettings, element, rewrite_str, text};
use url::Url;

use crate::manifest::OutboundLink;

/// Strict no-script, no-network Content-Security-Policy for archived pages (252 §10.1).
pub const STRICT_CSP: &str = "default-src 'none'; img-src data:; media-src data:; font-src data:; style-src 'unsafe-inline' data:; frame-src data:; form-action 'none'; base-uri 'none'";

/// Token-like query parameter names stripped from link `href`s on credentialed captures (252 §10.2).
const TOKEN_PARAM_NAMES: &[&str] = &[
    "token",
    "access_token",
    "id_token",
    "refresh_token",
    "sig",
    "signature",
    "key",
    "api_key",
    "apikey",
    "auth",
    "session",
    "session_id",
    "sid",
    "jwt",
    "secret",
];

/// Maximum `data-*` attribute byte size kept on credentialed captures (1 KB, 252 §10.2).
const CREDENTIALED_DATA_ATTR_CAP: usize = 1024;

/// Allowed tags in the Reader DOM (252 §10.1).
const READER_ALLOWED_TAGS: &[&str] = &[
    "article",
    "section",
    "div",
    "span",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "p",
    "br",
    "hr",
    "ul",
    "ol",
    "li",
    "dl",
    "dt",
    "dd",
    "blockquote",
    "pre",
    "code",
    "strong",
    "b",
    "em",
    "i",
    "u",
    "del",
    "s",
    "sub",
    "sup",
    "small",
    "mark",
    "abbr",
    "cite",
    "q",
    "time",
    "table",
    "thead",
    "tbody",
    "tfoot",
    "tr",
    "th",
    "td",
    "caption",
    "figure",
    "figcaption",
    "img",
    "picture",
    "a",
];

/// Tags removed together with all their descendants in the Reader DOM.
const READER_DROP_WITH_CONTENT: &[&str] = &[
    "script", "style", "noscript", "iframe", "frame", "frameset", "object", "embed", "applet",
    "form", "input", "textarea", "select", "button", "svg", "canvas", "audio", "video", "template",
    "head", "title", "meta", "link", "base",
];

/// Returns `true` if `name` is a token-like query parameter name (case-insensitive).
#[must_use]
pub fn is_token_param(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("x-amz-")
        || lower.starts_with("x-goog-")
        || TOKEN_PARAM_NAMES.contains(&lower.as_str())
}

/// Strip token-like query parameters from an `http(s)` URL (252 §10.2).
#[must_use]
pub fn strip_token_query_params(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return raw.to_owned();
    };
    if !matches!(url.scheme(), "http" | "https") {
        return raw.to_owned();
    }
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| !is_token_param(k))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut()
            .clear()
            .extend_pairs(kept.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    url.to_string()
}

fn is_dangerous_url(raw: &str) -> bool {
    let compact: String = raw
        .chars()
        .filter(|c| !c.is_ascii_control() && !c.is_ascii_whitespace())
        .collect();
    let lower = compact.to_ascii_lowercase();
    lower.starts_with("javascript:") || lower.starts_with("vbscript:")
}

/// Prepend [`STRICT_CSP`] `<meta>` inside `<head>` (or at document start if no `<head>` exists).
#[must_use]
pub fn inject_strict_csp(html: &str) -> String {
    let meta = format!(r#"<meta http-equiv="Content-Security-Policy" content="{STRICT_CSP}">"#);
    let injected = Rc::new(RefCell::new(false));
    let flag = injected.clone();
    let meta_clone = meta.clone();
    let rewritten = rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![
                // Drop any prior CSP meta tag so our strict policy is the sole authoritative one.
                element!("meta[http-equiv]", |el| {
                    if let Some(eq) = el.get_attribute("http-equiv")
                        && eq.trim().eq_ignore_ascii_case("content-security-policy")
                    {
                        el.remove();
                    }
                    Ok(())
                }),
                element!("head", move |el| {
                    let mut done = flag.borrow_mut();
                    if !*done {
                        el.prepend(&meta_clone, ContentType::Html);
                        *done = true;
                    }
                    Ok(())
                }),
            ],
            ..RewriteStrSettings::new()
        },
    )
    .unwrap_or_else(|_| html.to_owned());

    if *injected.borrow() {
        rewritten
    } else {
        format!("{meta}\n{rewritten}")
    }
}

/// Run the streaming `lol_html` sanitiser pass over `page.html` (252 §10.2) and inject [`STRICT_CSP`].
pub fn sanitize_page_html(html: &str, credentialed: bool) -> anyhow::Result<String> {
    let out = rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![
                // Remove all <script>, <base>, <object>, <embed>, <applet>, and JSON islands.
                element!(
                    "script, base, object, embed, applet, #__NEXT_DATA__, #__NUXT__",
                    |el| {
                        el.remove();
                        Ok(())
                    }
                ),
                // Remove <meta http-equiv="refresh"> and existing CSP meta tags (re-injected below).
                element!("meta[http-equiv]", |el| {
                    if let Some(v) = el.get_attribute("http-equiv") {
                        let lower = v.trim().to_ascii_lowercase();
                        if lower == "refresh" || lower == "content-security-policy" {
                            el.remove();
                        }
                    }
                    Ok(())
                }),
                // Remove <input type="hidden"> completely (CSRF tokens).
                element!("input", |el| {
                    if let Some(ty) = el.get_attribute("type")
                        && ty.trim().eq_ignore_ascii_case("hidden")
                    {
                        el.remove();
                        return Ok(());
                    }
                    // Strip ALL `value` attributes on inputs (passwords, form state, tokens).
                    el.remove_attribute("value");
                    Ok(())
                }),
                // Empty <textarea> contents.
                element!("textarea", |el| {
                    el.set_inner_content("", ContentType::Text);
                    Ok(())
                }),
                // Neutralize <form> actions.
                element!("form", |el| {
                    let _ = el.set_attribute("action", "#");
                    el.remove_attribute("formaction");
                    Ok(())
                }),
                // Strip on* handlers, javascript: URLs, large data-* on credentialed captures,
                // and token query strings on credentialed link hrefs.
                element!("*", move |el| {
                    let to_remove: Vec<String> = el
                        .attributes()
                        .iter()
                        .filter_map(|attr| {
                            let name = attr.name();
                            let lower = name.to_ascii_lowercase();
                            let val = attr.value();
                            if lower.starts_with("on") && lower.len() > 2 {
                                return Some(name);
                            }
                            if matches!(
                                lower.as_str(),
                                "href" | "src" | "xlink:href" | "action" | "formaction"
                            ) && is_dangerous_url(&val)
                            {
                                return Some(name);
                            }
                            if credentialed
                                && lower.starts_with("data-")
                                && val.len() > CREDENTIALED_DATA_ATTR_CAP
                            {
                                return Some(name);
                            }
                            None
                        })
                        .collect();
                    for name in to_remove {
                        el.remove_attribute(&name);
                    }
                    if credentialed
                        && el.tag_name().eq_ignore_ascii_case("a")
                        && let Some(href) = el.get_attribute("href")
                    {
                        let cleaned = strip_token_query_params(&href);
                        if cleaned != href {
                            let _ = el.set_attribute("href", &cleaned);
                        }
                    }
                    Ok(())
                }),
            ],
            ..RewriteStrSettings::new()
        },
    )
    .map_err(|e| anyhow::anyhow!("sanitize_page_html: {e}"))?;

    Ok(inject_strict_csp(&out))
}

/// Re-sanitise `reader.html` against the strict Reader allowlist (252 §10.1):
/// only semantic tags, `img[src^=data:]`, `a[href^=http]`; no `style`, no `class`, no scripts.
pub fn sanitize_reader_html(html: &str, credentialed: bool) -> anyhow::Result<String> {
    let allowed: HashSet<&'static str> = READER_ALLOWED_TAGS.iter().copied().collect();
    let drop_content: HashSet<&'static str> = READER_DROP_WITH_CONTENT.iter().copied().collect();

    let out = rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![element!("*", move |el| {
                let tag = el.tag_name().to_ascii_lowercase();
                if drop_content.contains(tag.as_str()) {
                    el.remove();
                    return Ok(());
                }
                if !allowed.contains(tag.as_str()) {
                    el.remove_and_keep_content();
                    return Ok(());
                }
                // Keep only allowlisted attributes per tag.
                let mut keep: Vec<(String, String)> = Vec::new();
                for attr in el.attributes() {
                    let name = attr.name().to_ascii_lowercase();
                    let val = attr.value();
                    match (tag.as_str(), name.as_str()) {
                        ("img", "src") => {
                            if val
                                .trim_start()
                                .to_ascii_lowercase()
                                .starts_with("data:image/")
                            {
                                keep.push(("src".to_owned(), val));
                            }
                        }
                        ("img", "alt" | "title" | "width" | "height") => {
                            keep.push((name, val));
                        }
                        ("a", "href") => {
                            let trimmed = val.trim();
                            if (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
                                && !is_dangerous_url(trimmed)
                            {
                                let cleaned = if credentialed {
                                    strip_token_query_params(trimmed)
                                } else {
                                    trimmed.to_owned()
                                };
                                keep.push(("href".to_owned(), cleaned));
                            }
                        }
                        ("a", "title") => keep.push((name, val)),
                        ("th" | "td", "colspan" | "rowspan") => keep.push((name, val)),
                        ("ol", "start") => keep.push((name, val)),
                        ("time", "datetime") => keep.push((name, val)),
                        ("abbr", "title") => keep.push((name, val)),
                        _ => {}
                    }
                }
                let all_names: Vec<String> = el.attributes().iter().map(|a| a.name()).collect();
                for name in all_names {
                    el.remove_attribute(&name);
                }
                if tag == "img" && !keep.iter().any(|(k, _)| k == "src") {
                    // Drop images whose src was not an inlined data: URI.
                    el.remove();
                    return Ok(());
                }
                for (k, v) in keep {
                    let _ = el.set_attribute(&k, &v);
                }
                if tag == "a" && el.get_attribute("href").is_some() {
                    let _ = el.set_attribute("rel", "noopener noreferrer");
                    let _ = el.set_attribute("target", "_blank");
                }
                Ok(())
            })],
            ..RewriteStrSettings::new()
        },
    )
    .map_err(|e| anyhow::anyhow!("sanitize_reader_html: {e}"))?;

    Ok(out)
}

/// Extract deduplicated outbound `http(s)` links from `html` for the pane viewer side rail (252 §10.1).
#[must_use]
pub fn extract_outbound_links(
    html: &str,
    base_url: &str,
    credentialed: bool,
    limit: usize,
) -> Vec<OutboundLink> {
    let base = Url::parse(base_url).ok();
    let seen = Rc::new(RefCell::new(HashSet::<String>::new()));
    let links = Rc::new(RefCell::new(Vec::<OutboundLink>::new()));
    let current_href = Rc::new(RefCell::new(Option::<String>::None));
    let current_text = Rc::new(RefCell::new(String::new()));

    let ch_el = current_href.clone();
    let ct_el = current_text.clone();
    let seen_el = seen.clone();
    let links_el = links.clone();

    let ch_txt = current_href.clone();
    let ct_txt = current_text.clone();

    let _ = rewrite_str(
        html,
        RewriteStrSettings {
            element_content_handlers: vec![
                element!("a[href]", move |el| {
                    if links_el.borrow().len() >= limit {
                        return Ok(());
                    }
                    let Some(raw) = el.get_attribute("href") else {
                        return Ok(());
                    };
                    let trimmed = raw.trim();
                    if trimmed.is_empty() || trimmed.starts_with('#') || is_dangerous_url(trimmed) {
                        return Ok(());
                    }
                    let resolved = Url::parse(trimmed)
                        .ok()
                        .or_else(|| base.as_ref().and_then(|b| b.join(trimmed).ok()));
                    let Some(u) = resolved else {
                        return Ok(());
                    };
                    if !matches!(u.scheme(), "http" | "https") {
                        return Ok(());
                    }
                    let final_url = if credentialed {
                        strip_token_query_params(u.as_str())
                    } else {
                        u.to_string()
                    };
                    *ch_el.borrow_mut() = Some(final_url);
                    ct_el.borrow_mut().clear();

                    let ch_end = ch_el.clone();
                    let ct_end = ct_el.clone();
                    let seen_end = seen_el.clone();
                    let links_end = links_el.clone();
                    type EndTagCb = Box<
                        dyn FnOnce(
                            &mut lol_html::html_content::EndTag<'_>,
                        )
                            -> Result<(), Box<dyn std::error::Error + Send + Sync>>,
                    >;
                    let cb: EndTagCb = Box::new(move |_| {
                        if let Some(url) = ch_end.borrow_mut().take() {
                            let text = ct_end
                                .borrow()
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ");
                            ct_end.borrow_mut().clear();
                            if links_end.borrow().len() < limit
                                && seen_end.borrow_mut().insert(url.clone())
                            {
                                let label = if text.is_empty() {
                                    url.clone()
                                } else {
                                    text.chars().take(120).collect()
                                };
                                links_end
                                    .borrow_mut()
                                    .push(OutboundLink { text: label, url });
                            }
                        }
                        Ok(())
                    });
                    el.on_end_tag(cb)?;
                    Ok(())
                }),
                text!("a[href]", move |t| {
                    if ch_txt.borrow().is_some() {
                        ct_txt.borrow_mut().push_str(t.as_str());
                    }
                    Ok(())
                }),
            ],
            ..RewriteStrSettings::new()
        },
    );

    links.borrow().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_sanitiser_strips_scripts_events_inputs_islands_and_adds_strict_csp() {
        let dirty = r#"<!doctype html>
<html>
<head>
  <meta http-equiv="refresh" content="0;url=https://evil.example/">
  <meta http-equiv="Content-Security-Policy" content="default-src * 'unsafe-inline'">
  <base href="https://evil.example/">
  <script>alert('xss')</script>
  <script id="__NEXT_DATA__" type="application/json">{"token":"secret-session"}</script>
  <script id="__NUXT__" type="application/json">{"auth":"secret"}</script>
</head>
<body onload="steal()">
  <a href="javascript:alert(1)" onclick="pwn()">click</a>
  <object data="x.swf"></object><embed src="y.swf">
  <form action="https://bank.example/transfer">
    <input type="hidden" name="csrf" value="tok_12345">
    <input type="password" name="pw" value="hunter2">
    <input type="text" name="email" value="alice@example.com">
    <textarea name="bio">private bio</textarea>
  </form>
  <p>Visible article text</p>
</body>
</html>"#;

        let clean = sanitize_page_html(dirty, false).unwrap();
        let lower = clean.to_ascii_lowercase();
        assert!(!lower.contains("<script"), "script tag survived: {clean}");
        assert!(!lower.contains("onload="), "onload survived: {clean}");
        assert!(!lower.contains("onclick="), "onclick survived: {clean}");
        assert!(
            !lower.contains("javascript:"),
            "javascript: survived: {clean}"
        );
        assert!(
            !lower.contains("http-equiv=\"refresh\""),
            "meta refresh survived: {clean}"
        );
        assert!(!lower.contains("<base"), "base tag survived: {clean}");
        assert!(!lower.contains("<object"), "object tag survived: {clean}");
        assert!(!lower.contains("<embed"), "embed tag survived: {clean}");
        assert!(
            !lower.contains("tok_12345"),
            "hidden CSRF token survived: {clean}"
        );
        assert!(
            !lower.contains("hunter2"),
            "password value survived: {clean}"
        );
        assert!(
            !lower.contains("alice@example.com"),
            "input value survived: {clean}"
        );
        assert!(
            !lower.contains("private bio"),
            "textarea content survived: {clean}"
        );
        assert!(
            !lower.contains("secret-session"),
            "__NEXT_DATA__ survived: {clean}"
        );
        assert!(
            !lower.contains("bank.example/transfer"),
            "form action survived: {clean}"
        );
        assert!(
            clean.contains("action=\"#\""),
            "form action not rewritten: {clean}"
        );
        assert!(clean.contains(STRICT_CSP), "strict CSP missing: {clean}");
        assert!(clean.contains("Visible article text"));
    }

    #[test]
    fn page_sanitiser_credentialed_strips_large_data_attrs_and_token_query_strings() {
        let big = "x".repeat(2048);
        let html = format!(
            r#"<html><head></head><body>
            <div data-state="{big}" data-small="ok">Hi</div>
            <a href="https://example.com/doc?id=42&token=abc&sig=def&X-Amz-Signature=999&auth=z&session=s1&key=k1&page=2">Link</a>
            </body></html>"#
        );
        let clean = sanitize_page_html(&html, true).unwrap();
        assert!(!clean.contains("data-state="), "large data-* survived");
        assert!(clean.contains("data-small=\"ok\""), "small data-* dropped");
        assert!(
            clean.contains("id=42"),
            "non-token query param dropped: {clean}"
        );
        assert!(
            clean.contains("page=2"),
            "non-token query param dropped: {clean}"
        );
        assert!(!clean.contains("token=abc"), "token survived: {clean}");
        assert!(!clean.contains("sig=def"), "sig survived: {clean}");
        assert!(
            !clean.contains("X-Amz-Signature"),
            "X-Amz-* survived: {clean}"
        );
        assert!(!clean.contains("auth=z"), "auth survived: {clean}");
        assert!(!clean.contains("session=s1"), "session survived: {clean}");
        assert!(!clean.contains("key=k1"), "key survived: {clean}");
    }

    #[test]
    fn reader_sanitiser_enforces_allowlist_and_drops_network_images() {
        let html = r#"<article class="prose" style="color:red">
            <h1 onclick="bad()">Title</h1>
            <p class="lead">Hello <a href="https://example.com/?token=secret&x=1" style="font:bold">world</a></p>
            <img src="https://tracker.example/pixel.gif" alt="tracker">
            <img src="data:image/png;base64,AAAA" alt="diagram" class="fig">
            <script>evil()</script>
            <iframe src="https://evil.example"></iframe>
        </article>"#;

        let clean = sanitize_reader_html(html, true).unwrap();
        assert!(!clean.contains("class="), "class survived: {clean}");
        assert!(!clean.contains("style="), "style survived: {clean}");
        assert!(!clean.contains("onclick="), "onclick survived: {clean}");
        assert!(!clean.contains("<script"), "script survived: {clean}");
        assert!(!clean.contains("<iframe"), "iframe survived: {clean}");
        assert!(
            !clean.contains("tracker.example"),
            "remote img survived: {clean}"
        );
        assert!(
            clean.contains("data:image/png;base64,AAAA"),
            "data img dropped: {clean}"
        );
        assert!(
            clean.contains("https://example.com/?x=1"),
            "safe link dropped: {clean}"
        );
        assert!(
            !clean.contains("token=secret"),
            "credentialed token survived: {clean}"
        );
    }

    #[test]
    fn extract_outbound_links_resolves_and_strips_credentialed_tokens() {
        let html = r##"<html><body>
            <a href="/docs/intro?token=abc&v=1">Intro Guide</a>
            <a href="https://rust-lang.org">Rust</a>
            <a href="javascript:void(0)">Ignore</a>
            <a href="#section">Anchor</a>
        </body></html>"##;
        let links = extract_outbound_links(html, "https://example.com/a/b", true, 20);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].url, "https://example.com/docs/intro?v=1");
        assert_eq!(links[0].text, "Intro Guide");
        assert_eq!(links[1].url, "https://rust-lang.org/");
    }
}
